//! Shared process plumbing: own process group, capped stream capture,
//! deadline handling and group kill.
//!
//! Output is drained on dedicated threads no matter how much a child writes,
//! while only the first `max_output` bytes per stream are kept. A flooding
//! child therefore cannot deadlock on a full pipe or grow the host's memory.

use std::io::{self, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::backend::RunningProcess;
use crate::types::{ExecError, ExecOutcome};

/// How long to wait for the pipe readers after the child was reaped. A
/// descendant that escaped the process group may keep a pipe open; its
/// stream is then reported empty rather than blocking the caller forever.
const STREAM_GRACE: Duration = Duration::from_secs(2);

/// Bytes kept from one stream plus whether anything was dropped.
#[derive(Debug, Default)]
struct CapturedOutput {
    bytes: Vec<u8>,
    truncated: bool,
}

/// A child in its own process group with captured, capped streams.
pub(crate) struct SpawnedChild {
    child: Option<Child>,
    pid: Option<u32>,
    stdout: Option<Receiver<CapturedOutput>>,
    stderr: Option<Receiver<CapturedOutput>>,
}

/// Configure `command` for capture, put it in its own process group, start
/// it and begin draining stdout/stderr.
pub(crate) fn spawn_with_capture(
    mut command: Command,
    max_output: usize,
) -> io::Result<SpawnedChild> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // New process group whose id is the child's PID, so a timeout or
        // cancel can kill descendants together with the leader.
        command.process_group(0);
    }
    let mut child = command.spawn()?;
    let pid = Some(child.id());
    let stdout = child
        .stdout
        .take()
        .map(|reader| capture_stream(reader, max_output));
    let stderr = child
        .stderr
        .take()
        .map(|reader| capture_stream(reader, max_output));
    Ok(SpawnedChild {
        child: Some(child),
        pid,
        stdout,
        stderr,
    })
}

/// Read `reader` to EOF on a thread, keeping at most `cap` bytes.
fn capture_stream<R: Read + Send + 'static>(mut reader: R, cap: usize) -> Receiver<CapturedOutput> {
    let (sender, receiver) = sync_channel(1);
    let _: JoinHandle<()> = std::thread::spawn(move || {
        let mut output = CapturedOutput::default();
        let mut buffer = [0u8; 8192];
        loop {
            match reader.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    let room = cap.saturating_sub(output.bytes.len());
                    let keep = room.min(read);
                    output.bytes.extend_from_slice(&buffer[..keep]);
                    if keep < read {
                        output.truncated = true;
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        // The receiver may be gone when the caller gave up on a stream; the
        // captured bytes are simply dropped in that case.
        let _ = sender.send(output);
    });
    receiver
}

impl SpawnedChild {
    /// SIGKILL the child's process group, then the child itself as a fallback.
    pub(crate) fn kill_group(&mut self) {
        if let Some(pid) = self.pid {
            #[cfg(unix)]
            {
                // SAFETY: `pid` is the leader of a group created with
                // `process_group(0)`; a negative pid signals that group.
                unsafe {
                    libc::kill(-(pid as libc::pid_t), libc::SIGKILL);
                }
            }
        }
        if let Some(child) = self.child.as_mut() {
            let _ = child.kill();
        }
    }

    fn collect(&mut self, timeout: Duration) -> (CapturedOutput, CapturedOutput) {
        let collect_one = |receiver: Option<Receiver<CapturedOutput>>, timeout: Duration| {
            let Some(receiver) = receiver else {
                return CapturedOutput::default();
            };
            receiver.recv_timeout(timeout).unwrap_or_default()
        };
        // Both readers run in parallel and share the same grace period.
        let deadline = Instant::now() + timeout;
        let stdout = collect_one(self.stdout.take(), timeout);
        let remaining = deadline.saturating_duration_since(Instant::now());
        let stderr = collect_one(self.stderr.take(), remaining);
        (stdout, stderr)
    }
}

impl RunningProcess for SpawnedChild {
    fn pid(&self) -> Option<u32> {
        self.pid
    }

    fn kill(&mut self) {
        self.kill_group();
    }

    fn wait(mut self: Box<Self>, timeout: Option<Duration>) -> Result<ExecOutcome, ExecError> {
        let started = Instant::now();
        let deadline = timeout.map(|timeout| started + timeout);
        let mut timed_out = false;
        // Take the child out of `self` so the loop can call `self.kill_group()`
        // (which signals by PID) while still holding the `Child` handle.
        let mut child = self.child.take();
        let status = loop {
            let Some(handle) = child.as_mut() else {
                break None;
            };
            match handle.try_wait() {
                Ok(Some(status)) => break Some(status),
                Ok(None) => {
                    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                        timed_out = true;
                        self.kill_group();
                        match handle.wait() {
                            Ok(status) => break Some(status),
                            Err(error) => {
                                return Err(ExecError::Backend(format!(
                                    "waiting for the timed-out process: {error}"
                                )));
                            }
                        }
                    }
                    let elapsed = started.elapsed();
                    let nap = if elapsed < Duration::from_millis(200) {
                        Duration::from_millis(2)
                    } else {
                        Duration::from_millis(10)
                    };
                    std::thread::sleep(nap);
                }
                Err(error) => {
                    self.kill_group();
                    let _ = handle.wait();
                    return Err(ExecError::Backend(format!(
                        "polling process state: {error}"
                    )));
                }
            }
        };
        // Every path above leaves the child either reaped or dropped by the
        // early returns. Clear the PID so later kill calls are no-ops and
        // cannot signal a recycled PID.
        drop(child);
        self.pid = None;

        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let (exit_code, signal) = match status {
            Some(status) => exit_code_and_signal(status),
            None => (None, None),
        };
        let (stdout, stderr) = self.collect(STREAM_GRACE);
        Ok(ExecOutcome {
            exit_code,
            signal,
            stdout: stdout.bytes,
            stderr: stderr.bytes,
            stdout_truncated: stdout.truncated,
            stderr_truncated: stderr.truncated,
            timed_out,
            duration_ms: elapsed_ms,
        })
    }
}

fn exit_code_and_signal(status: std::process::ExitStatus) -> (Option<i32>, Option<i32>) {
    if let Some(code) = status.code() {
        return (Some(code), None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        (None, status.signal())
    }
    #[cfg(not(unix))]
    {
        (None, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_keeps_the_first_bytes_and_flags_truncation() {
        let child = spawn_with_capture(
            {
                let mut command = Command::new("/bin/sh");
                command.args(["-c", "printf 'abcdefghij'; printf 'xyz' >&2"]);
                command
            },
            4,
        )
        .expect("spawn");
        let outcome = Box::new(child).wait(Some(Duration::from_secs(5))).unwrap();
        assert_eq!(outcome.exit_code, Some(0));
        assert_eq!(outcome.stdout, b"abcd");
        assert!(outcome.stdout_truncated);
        assert_eq!(outcome.stderr, b"xyz");
        assert!(!outcome.stderr_truncated);
        assert!(!outcome.timed_out);
    }
}
