//! Claude Code's account, asked of `claude` itself. Its credentials stay its
//! own: nothing here reads, stores or sends them.

use tokio::io::AsyncReadExt;

use super::*;

/// The answer comes back in under a second; this bounds a stuck child.
const TIMEOUT: Duration = Duration::from_secs(10);

impl ClaudeHarness {
    /// `claude <args>` on the binary runs use.
    pub fn cli_command(&self, args: &[&str]) -> Result<Command, HarnessError> {
        let exe = self.resolve_executable()?;
        let mut cmd = Command::new(&exe);
        crate::compose_child_path(&mut cmd, &exe);
        cmd.args(args);
        cmd.kill_on_drop(true);
        Ok(cmd)
    }

    /// What `claude auth status --json` says. Signed out is an answer too
    /// (`loggedIn: false`, with a failing exit code).
    pub async fn auth_status(&self) -> Result<Value, HarnessError> {
        let mut cmd = self.cli_command(&["auth", "status", "--json"])?;
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut child = cmd.spawn().map_err(HarnessError::Io)?;
        let mut out = Vec::new();
        let read = async {
            match child.stdout.take() {
                Some(mut stdout) => stdout.read_to_end(&mut out).await,
                None => Ok(0),
            }
        };
        let read = tokio::time::timeout(TIMEOUT, read).await;
        shutdown_child(&mut child, self.kill_grace).await;
        read.map_err(|_| HarnessError::Protocol("claude auth status timed out".into()))?
            .map_err(HarnessError::Io)?;
        serde_json::from_slice(&out)
            .map_err(|_| HarnessError::Protocol("claude auth status did not print JSON".into()))
    }

    /// The data behind Claude Code's own `/usage`, over its control channel.
    /// No message is sent, so it costs no tokens. `skip_behaviors` leaves out
    /// a slow scan of local sessions.
    pub async fn usage(&self) -> Result<Value, HarnessError> {
        let request = serde_json::json!({ "subtype": "get_usage", "skip_behaviors": true });
        let reply = self.probe(None, Some(request)).await?;
        Ok(reply.get("response").cloned().unwrap_or(Value::Null))
    }
}
