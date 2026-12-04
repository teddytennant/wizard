//! Adding and removing a provider from the provider list: wizard's add menu, the one or two
//! fields a row needs, and the check. Wizard does the checking and the storing; what is typed
//! here goes to it as a `/provider add` that is not echoed and not kept in history.

use agent_core::providers::{self, Addable, Needs};

use crate::app::App;
use crate::menu::{Kind, List};

/// Which field of a form is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Url,
    Account,
    Key,
}

/// A provider being added, with what was typed for it so far.
#[derive(Clone, Debug)]
pub struct Form {
    pub item: Addable,
    pub url: String,
    pub account: String,
    pub step: Step,
}

/// Where the add flow is.
#[derive(Clone, Debug)]
pub enum Adding {
    /// wizard's add menu is on its way, or open.
    Menu(Vec<Addable>),
    /// A field is open.
    Form(Form),
    /// The `/provider add` is with wizard; its answer decides.
    Checking(Form),
}

/// The provider list, asked for again: it opens on the provider in use.
pub fn open_list(app: &mut App) {
    app.adding = None;
    app.provider_wanted = true;
    app.menu = Some(List::providers_loading(Kind::Providers, ""));
    app.quiet_command("/provider");
}

/// The last row of the provider list: what can be added.
pub fn open_add(app: &mut App) {
    app.adding = Some(Adding::Menu(Vec::new()));
    app.menu = Some(List::providers_loading(Kind::AddProvider, ""));
    app.quiet_command("/provider add");
}

/// Enter on a row of the add menu: a field for what it needs, or straight to the check.
pub fn pick(app: &mut App, id: &str) {
    let Some(Adding::Menu(rows)) = &app.adding else {
        return;
    };
    let Some(item) = rows.iter().find(|r| r.id == id).cloned() else {
        return;
    };
    let step = match item.needs {
        Needs::Nothing => None,
        Needs::Key => Some(Step::Key),
        Needs::AccountAndKey => Some(Step::Account),
        Needs::Url => Some(Step::Url),
    };
    let mut form = Form {
        item,
        url: String::new(),
        account: String::new(),
        step: step.unwrap_or(Step::Key),
    };
    match step {
        Some(_) => ask(app, form, ""),
        None => {
            form.step = Step::Key;
            check(app, form, "");
        }
    }
}

/// Open the field for `form`'s step, under `error` when the last try failed.
fn ask(app: &mut App, form: Form, error: &str) {
    let label = &form.item.label;
    let what = match (form.step, form.item.needs) {
        (Step::Url, _) => "the server's base URL, like http://127.0.0.1:8080/v1".to_string(),
        (Step::Account, _) => format!("{label} account id"),
        (Step::Key, Needs::Url) => "its key, or enter alone if it takes none".to_string(),
        (Step::Key, _) => format!("{label} key"),
    };
    let note = match error {
        "" => what,
        error => format!("{error} · {what}"),
    };
    app.menu = Some(List::field(note, form.step == Step::Key));
    app.adding = Some(Adding::Form(form));
}

/// Enter in a field: on to the next one, or to the check.
pub fn submit(app: &mut App) {
    let Some(Adding::Form(mut form)) = app.adding.take() else {
        return;
    };
    let typed = app
        .menu
        .as_ref()
        .map(|m| m.query.trim().to_string())
        .unwrap_or_default();
    match form.step {
        // an empty answer is not one: the field stays
        Step::Url | Step::Account if typed.is_empty() => app.adding = Some(Adding::Form(form)),
        Step::Key if typed.is_empty() && form.item.needs != Needs::Url => {
            app.adding = Some(Adding::Form(form));
        }
        Step::Url => {
            form.url = typed;
            form.step = Step::Key;
            ask(app, form, "");
        }
        Step::Account => {
            form.account = typed;
            form.step = Step::Key;
            ask(app, form, "");
        }
        Step::Key => check(app, form, &typed),
    }
}

/// Hand the provider to wizard, which asks it one thing before it stores anything.
fn check(app: &mut App, form: Form, key: &str) {
    let line = providers::add_command(&form.item, &form.url, &form.account, key);
    let note = format!("checking {}…", form.item.label);
    app.menu = Some(List::providers_loading(Kind::Providers, &note));
    app.adding = Some(Adding::Checking(form));
    app.quiet_command(&line);
}

/// wizard said `text` while the add flow is open. True when it was the flow's to take: the
/// add menu, or the verdict on a check.
pub fn answer(app: &mut App, text: &str) -> bool {
    match app.adding.take() {
        Some(Adding::Menu(rows)) if rows.is_empty() => match providers::add_menu(text) {
            Some(rows) => {
                // only if the loading list is still what is open
                if app
                    .menu
                    .as_ref()
                    .is_some_and(|m| m.kind == Kind::AddProvider)
                {
                    app.menu = Some(List::add_menu(&rows));
                    app.adding = Some(Adding::Menu(rows));
                }
                true
            }
            None => {
                app.adding = Some(Adding::Menu(rows));
                false
            }
        },
        Some(Adding::Checking(_)) if providers::added(text) => {
            // back to the list, which opens on what was just added
            open_list(app);
            true
        }
        Some(Adding::Checking(form)) => {
            // wizard's own words for what is wrong, then the same field again
            let error = text.lines().next().unwrap_or("").trim_end_matches('.');
            let error = error.trim_end_matches(". Nothing was added");
            match form.item.needs {
                Needs::Nothing => {
                    app.menu = None;
                    app.flash(error.to_string());
                }
                // a refused key is typed again; anything else was the URL
                Needs::Url if !error.contains("rejected") => {
                    let mut form = form;
                    form.step = Step::Url;
                    ask(app, form, error);
                }
                _ => ask(app, form, error),
            }
            true
        }
        other => {
            app.adding = other;
            false
        }
    }
}

/// Delete on a row of the provider list: the first asks, the second removes and the list
/// comes back.
pub fn remove(app: &mut App) {
    let Some(m) = app.menu.as_mut() else {
        return;
    };
    let Some(name) = m.selected().map(|item| item.value.clone()) else {
        return;
    };
    if name == crate::menu::PROVIDER_ADD {
        return;
    }
    let question = format!("del again removes {name} · esc keeps it");
    if m.note != question {
        m.note = question;
        return;
    }
    app.quiet_command(&format!("/provider remove {name}"));
    open_list(app);
}
