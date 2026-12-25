//! The OpenSSH process behind one relay, and an end to it that cannot hang.
//!
//! The relay's `ssh` is not alone. A `ProxyJump` starts a second `ssh`, and a
//! `ControlMaster` of the user's configuration leaves one behind on purpose.
//! Either inherits the relay's stderr and may outlive it, so neither the end
//! of that pipe nor the death of the first `ssh` says the rest is gone.

use std::process::ExitStatus;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tend::fleet::FLEET_MAX_DIAGNOSTIC_BYTES;
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::task::JoinHandle;

/// How long an ended relay's `ssh` may take to exit, and its last words to
/// arrive. Commands for the host wait meanwhile.
const END_GRACE: Duration = Duration::from_secs(1);

/// The relay's `ssh`, which leads its own process group: ending it ends the
/// `ssh -W` of a `ProxyJump` with it.
pub(super) struct RelayChild(Child);

impl RelayChild {
    pub(super) fn spawn(command: &mut Command) -> std::io::Result<Self> {
        #[cfg(unix)]
        command.process_group(0);
        command.kill_on_drop(true).spawn().map(Self)
    }

    pub(super) fn take_pipes(&mut self) -> Option<(ChildStdin, ChildStdout, ChildStderr)> {
        Some((
            self.0.stdin.take()?,
            self.0.stdout.take()?,
            self.0.stderr.take()?,
        ))
    }

    pub(super) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        self.0.try_wait()
    }

    /// Let `ssh` exit by itself, so it can say why, then end what is left.
    pub(super) async fn exited(&mut self) {
        let _ = tokio::time::timeout(END_GRACE, self.0.wait()).await;
        self.end().await;
    }

    pub(super) async fn end(&mut self) {
        self.kill_group();
        let _ = tokio::time::timeout(END_GRACE, self.0.kill()).await;
    }

    /// Only while `ssh` is unreaped, so its id cannot name another group. An
    /// `ssh` that exited by itself ended its proxy on the way out.
    #[cfg_attr(not(unix), allow(clippy::unused_self))] // no groups there
    fn kill_group(&self) {
        #[cfg(unix)]
        if let Some(leader) = self.0.id().and_then(|id| i32::try_from(id).ok()) {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(leader),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
    }
}

impl Drop for RelayChild {
    fn drop(&mut self) {
        self.kill_group();
    }
}

#[cfg(test)]
impl RelayChild {
    pub(super) async fn wait(&mut self) -> std::io::Result<ExitStatus> {
        self.0.wait().await
    }
}

#[cfg(test)]
impl From<Child> for RelayChild {
    fn from(child: Child) -> Self {
        Self(child)
    }
}

/// The first bytes of the relay's stderr, read until it ends or is given up.
pub(super) struct StderrTail {
    kept: Arc<Mutex<Vec<u8>>>,
    reader: JoinHandle<()>,
}

impl StderrTail {
    pub(super) fn read<R>(mut stderr: R) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
    {
        let kept = Arc::new(Mutex::new(Vec::new()));
        let into = Arc::clone(&kept);
        let reader = tokio::spawn(async move {
            let mut chunk = [0_u8; 4096];
            while let Ok(read @ 1..) = stderr.read(&mut chunk).await {
                let mut kept = into.lock().unwrap_or_else(PoisonError::into_inner);
                let room = FLEET_MAX_DIAGNOSTIC_BYTES.saturating_sub(kept.len());
                kept.extend_from_slice(&chunk[..read.min(room)]);
            }
        });
        Self { kept, reader }
    }

    /// What arrived. A process that outlived the relay may hold the pipe open
    /// for hours, so its end is awaited only briefly.
    pub(super) async fn finish(mut self) -> String {
        let _ = tokio::time::timeout(END_GRACE, &mut self.reader).await;
        let kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        String::from_utf8_lossy(&kept).into_owned()
    }
}

impl Drop for StderrTail {
    /// Closes the pipe, which a detached reader would keep open.
    fn drop(&mut self) {
        self.reader.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stderr_held_open_by_another_process_does_not_hold_the_relay() {
        // The writer stays open, as in an `ssh` master left behind.
        let (mut writer, reader) = tokio::io::duplex(64);
        let tail = StderrTail::read(reader);
        tokio::io::AsyncWriteExt::write_all(&mut writer, b"last words")
            .await
            .unwrap();
        let said = tokio::time::timeout(Duration::from_secs(20), tail.finish())
            .await
            .expect("the wait is bounded");
        assert_eq!(said, "last words");
    }

    /// `sh` in place of `ssh`, with a `sleep` it started that holds stderr.
    #[cfg(unix)]
    #[tokio::test]
    async fn ending_the_relay_ends_what_it_started() {
        use std::process::Stdio;
        use tokio::io::{AsyncBufReadExt as _, BufReader};

        for dropped in [false, true] {
            let mut child = RelayChild::spawn(
                Command::new("sh")
                    .args(["-c", "sleep 600 & echo $!; wait"])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped()),
            )
            .unwrap();
            let (_stdin, stdout, mut stderr) = child.take_pipes().unwrap();
            let mut started = String::new();
            BufReader::new(stdout)
                .read_line(&mut started)
                .await
                .unwrap();
            assert!(started.trim().parse::<u32>().is_ok(), "{started:?}");
            if dropped {
                drop(child);
            } else {
                child.end().await;
            }
            // The pipe ends only once the last process holding it is gone.
            let read = tokio::time::timeout(Duration::from_secs(20), stderr.read(&mut [0; 1]))
                .await
                .expect("nothing the relay started is left")
                .unwrap();
            assert_eq!(read, 0);
        }
    }
}
