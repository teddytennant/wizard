//! Before the first model call, score the request against the available skills.
//! Load the bodies of skills that clear `skill_min` next to the skills index.
//!
//! ## The system prompt is decided once
//!
//! It is the prefix of every request, so rewriting it on a later prompt would
//! throw the provider's prompt cache away. The first prompt's answer is
//! therefore final for the system prompt. A later prompt is still scored, and
//! a skill it needs that is not loaded yet is appended after it as
//! a system note, which leaves everything before it byte-identical.
//!
//! A call that fails or times out pins the unrouted prompt for the same
//! reason: the full prompt has gone out once, so it stays.

use std::time::Instant;

use tokio::sync::mpsc;

use super::prompts::PromptSection;
use super::{Agent, AgentEvent, emit};
use crate::agent::decisions::{Question, Scores};
use crate::agent::skills::Skill;
use crate::config::DecisionsConfig;
use crate::llm::ChatMessage;

pub const MAX_SKILLS: usize = 3;
pub const MAX_SKILL_CHARS: usize = 8000;

/// What routing put in the system prompt. Fixed once set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Routing {
    /// Skills whose bodies sit in the system prompt.
    pub skills: Vec<String>,
    /// Skill names sent since as trailing notes.
    pub added: Vec<String>,
}

/// A skill routing may load: listed in the prompt, with a body that is not
/// already resident.
fn loadable(skill: &Skill) -> bool {
    crate::agent::skills::skill_visible(skill)
        && !skill.meta.always
        && !skill.body.trim().is_empty()
}

fn skill_question(index: usize, skill: &Skill) -> Question {
    Question::new(
        format!("skill_{index}"),
        format!(
            "A set of instructions named \"{}\" is available. It is for: {} Answer yes only when the user's request is that kind of task, so these instructions would help do it. Answer no for any other kind of task, and for greetings and small talk.",
            skill.name,
            skill
                .meta
                .description
                .as_deref()
                .unwrap_or(&skill.name)
                .trim()
        ),
    )
}

/// The skills in `asked` that clear `min`, best first, within the count and
/// size bounds.
fn pick_skills(asked: &[&Skill], scores: &Scores, min: f64) -> Vec<String> {
    let mut ranked: Vec<(&Skill, f64)> = asked
        .iter()
        .enumerate()
        .filter_map(|(i, s)| Some((*s, *scores.get(&format!("skill_{i}"))?)))
        .filter(|(_, p)| *p >= min)
        .collect();
    ranked.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.name.cmp(&b.0.name)));
    let mut used = 0;
    let mut loaded = Vec::new();
    for (skill, _) in ranked {
        let size = skill.body.chars().count();
        if loaded.len() < MAX_SKILLS && used + size <= MAX_SKILL_CHARS {
            used += size;
            loaded.push(skill.name.clone());
        }
    }
    loaded
}

fn skill_bodies(skills: &[Skill], names: &[String]) -> String {
    names
        .iter()
        .filter_map(|name| skills.iter().find(|s| &s.name == name))
        .map(|s| format!("### {}\n\n{}", s.name, s.body.trim()))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Insert the selected skill bodies after the index.
pub fn apply(sections: &mut Vec<PromptSection>, skills: &[Skill], routing: &Routing) {
    let bodies = skill_bodies(skills, &routing.skills);
    if let Some(index) = sections.iter().position(|s| s.name == "skills")
        && !bodies.is_empty()
    {
        sections.insert(
            index + 1,
            PromptSection {
                name: "skills-loaded",
                text: format!(
                    "## Skills for this task\n\nThese skills were chosen for this task and are already loaded. Follow them.\n\n{bodies}"
                ),
            },
        );
    }
}

fn list(names: &[String]) -> String {
    if names.is_empty() {
        return "none".to_string();
    }
    names.join(", ")
}

fn system_prompt_tokens(agent: &Agent) -> u64 {
    let chars = agent
        .history
        .first()
        .map_or(0, |m| m.text().chars().count());
    crate::llm::estimate_tokens_from_chars(chars)
}

impl Agent {
    /// Route `input` (see the module docs). Returns the trailing note a later
    /// prompt's additions travel in, for the caller to push after the user
    /// message. Does nothing unless a decision model is configured.
    pub(super) async fn route(
        &mut self,
        input: &str,
        events: &mpsc::Sender<AgentEvent>,
    ) -> Option<ChatMessage> {
        let provider = self.decisions.clone()?;
        let config: DecisionsConfig = self.config.decisions.clone().unwrap_or_default();
        let first = self.routing.is_none();
        let held = |name: &str| {
            self.routing
                .as_ref()
                .is_some_and(|r| r.skills.iter().chain(&r.added).any(|n| n == name))
        };

        let skills: Vec<&Skill> = self
            .skills
            .iter()
            .filter(|s| loadable(s) && !held(&s.name))
            .collect();
        if skills.is_empty() {
            self.routing.get_or_insert_default();
            return None;
        }
        let questions: Vec<Question> = skills
            .iter()
            .enumerate()
            .map(|(i, s)| skill_question(i, s))
            .collect();

        let started = Instant::now();
        let answer = tokio::time::timeout(config.timeout(), provider.decide(input, &questions));
        let scores = match answer.await {
            Ok(Ok(scores)) => scores,
            failed => {
                match failed {
                    Ok(Err(err)) => tracing::warn!("decisions: {err:#}"),
                    _ => tracing::warn!("decisions: no answer in {} ms", config.timeout_ms),
                }
                self.routing.get_or_insert_default();
                return None;
            }
        };
        let ms = started.elapsed().as_millis();
        let picked_skills = pick_skills(&skills, &scores, config.skill_min);

        let (summary, note) = if first {
            let unrouted = system_prompt_tokens(self);
            self.routing = Some(Routing {
                skills: picked_skills.clone(),
                added: Vec::new(),
            });
            self.refresh_system_prompt();
            let summary = format!(
                "routed in {ms} ms: skills {}; system prompt ~{} tokens, ~{unrouted} unrouted",
                list(&picked_skills),
                system_prompt_tokens(self),
            );
            (summary, None)
        } else {
            let bodies = skill_bodies(&self.skills, &picked_skills);
            let summary = format!("routed in {ms} ms: added {}", list(&picked_skills));
            self.routing
                .get_or_insert_default()
                .added
                .extend(picked_skills);
            let note = (!bodies.is_empty()).then(|| ChatMessage::system(format!(
                "[routing] This request also calls for the guidance below. Follow it.\n\n## Skills for this task\n\n{bodies}"
            )));
            (summary, note)
        };
        emit(events, AgentEvent::Notice(summary.clone())).await;
        self.turn_routing = Some(summary);
        note
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::skills::SkillMeta;

    fn skill(name: &str, body: &str) -> Skill {
        Skill {
            name: name.to_string(),
            path: format!("/skills/{name}/SKILL.md").into(),
            meta: SkillMeta {
                description: Some(format!("{name} work.")),
                ..SkillMeta::default()
            },
            body: body.to_string(),
        }
    }

    fn scores(pairs: &[(&str, f64)]) -> Scores {
        pairs.iter().map(|(k, v)| (k.to_string(), *v)).collect()
    }

    #[test]
    fn skills_load_best_first_within_the_count_and_size_caps() {
        let installed = [
            skill("a", "x"),
            skill("b", "x"),
            skill("c", "x"),
            skill("d", "x"),
            skill("e", "x"),
        ];
        let asked: Vec<&Skill> = installed.iter().collect();
        let s = scores(&[
            ("skill_0", 0.6),
            ("skill_1", 0.59),
            ("skill_2", 0.9),
            ("skill_3", 0.7),
            ("skill_4", 0.8),
        ]);
        assert_eq!(pick_skills(&asked, &s, 0.6), ["c", "e", "d"]);
        assert!(pick_skills(&asked, &Scores::new(), 0.6).is_empty());

        let big = [
            skill("a", &"x".repeat(5000)),
            skill("b", &"y".repeat(5000)),
            skill("c", &"z".repeat(2000)),
        ];
        let asked: Vec<&Skill> = big.iter().collect();
        let s = scores(&[("skill_0", 0.9), ("skill_1", 0.8), ("skill_2", 0.7)]);
        assert_eq!(pick_skills(&asked, &s, 0.6), ["a", "c"]);
    }

    #[test]
    fn a_skill_question_carries_the_name_and_description() {
        let q = skill_question(2, &skill("frontend", "- body"));
        assert_eq!(q.name, "skill_2");
        assert!(q.instructions.contains("named \"frontend\""));
        assert!(
            q.instructions
                .contains("It is for: frontend work. Answer yes only")
        );
    }

    fn sections(skills: &[Skill]) -> Vec<PromptSection> {
        let mut sections = vec![PromptSection {
            name: "personality",
            text: crate::agent::prompts::GENIE_SYSTEM_PROMPT.to_string(),
        }];
        let index = crate::agent::skills::render_for_prompt(skills);
        if !index.is_empty() {
            sections.push(PromptSection {
                name: "skills",
                text: index,
            });
        }
        sections.push(PromptSection {
            name: "memory",
            text: "## Memory".to_string(),
        });
        sections
    }

    #[test]
    fn applying_a_routing_loads_bodies_after_the_index() {
        let skills = [
            skill("frontend", "- Use the design tokens."),
            skill("git", "- Rebase."),
        ];
        let before = sections(&skills);
        let mut routed = before.clone();
        apply(
            &mut routed,
            &skills,
            &Routing {
                skills: vec!["frontend".to_string()],
                added: Vec::new(),
            },
        );
        let names: Vec<&str> = routed.iter().map(|s| s.name).collect();
        assert_eq!(names, ["personality", "skills", "skills-loaded", "memory"]);
        assert_eq!(routed[0], before[0]);
        assert_eq!(routed[1], before[1], "the index is untouched");
        assert!(
            routed[2]
                .text
                .contains("### frontend\n\n- Use the design tokens.")
        );
        assert!(!routed[2].text.contains("Rebase"));

        let mut unrouted = before.clone();
        apply(&mut unrouted, &skills, &Routing::default());
        assert_eq!(unrouted, before);

        let mut overridden = before.clone();
        overridden[0].text = "A harness wrote this.".to_string();
        apply(&mut overridden, &skills, &Routing::default());
        assert_eq!(overridden[0].text, "A harness wrote this.");
    }

    #[test]
    fn a_skill_that_is_hidden_resident_or_empty_is_not_asked_about() {
        assert!(loadable(&skill("a", "- body")));
        assert!(!loadable(&skill("a", "  ")));
        let mut resident = skill("a", "- body");
        resident.meta.always = true;
        assert!(!loadable(&resident));
        let mut gated = skill("a", "- body");
        gated.meta.when_env = vec!["WIZARD_TEST_ROUTING_ENV_THAT_IS_NOT_SET".to_string()];
        assert!(!loadable(&gated));
    }
}
