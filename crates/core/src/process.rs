//! Runs a command to its end, and keeps what it printed.
use std::{collections::VecDeque, os::fd::OwnedFd, process::Stdio, time::{Duration, Instant}};

use anyhow::{Context, Result};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::unix::pipe::Receiver, process::Command};

/// The most text to keep from each end. One noisy test run would otherwise fill the conversation.
const KEEP: usize = 12_000;

pub struct Output {
    pub text: String,
    /// None if a signal ended it, ours included.
    pub code: Option<i32>,
    pub time: Duration,
    pub timed_out: bool,
}

/// Ends a command and everything it started, even if Nova stops waiting halfway.
struct Group(i32);

impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: kill only takes numbers. The group was made for this command.
        unsafe { libc::kill(-self.0, libc::SIGKILL) };
    }
}

pub async fn run(mut command: Command, input: Option<&[u8]>, limit: Duration) -> Result<Output> {
    // One pipe for both, so errors stay next to the output they belong to.
    let (reader, writer) = std::io::pipe()?;
    command
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(writer.try_clone()?)
        .stderr(writer)
        .env_remove("TENSORAI_API_KEY")
        .envs([("PAGER", "cat"), ("GIT_PAGER", "cat"), ("NO_COLOR", "1"), ("TERM", "dumb")])
        .process_group(0);
    let started = Instant::now();
    let mut child = command.spawn().with_context(|| format!("can't start {}", command.as_std().get_program().display()))?;
    drop(command); // It holds the pipe's other end open.
    let _group = Group(child.id().context("the command ended too soon")? as i32);

    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        let _ = stdin.write_all(input).await; // If it stopped reading, its exit code says why.
    }

    let mut reader = Receiver::from_owned_fd(OwnedFd::from(reader))?;
    let (mut clip, mut buffer) = (Clip::default(), vec![0; 16 * 1024]);
    let (mut open, mut status) = (true, None);
    let mut deadline = tokio::time::Instant::now() + limit;
    let mut timed_out = false;
    while open || status.is_none() {
        tokio::select! {
            read = reader.read(&mut buffer), if open => match read {
                Ok(0) | Err(_) => open = false,
                Ok(n) => clip.push(&buffer[..n]),
            },
            ended = child.wait(), if status.is_none() => {
                status = Some(ended?);
                // Something it left running may hold the pipe. Take what's there, then stop.
                deadline = tokio::time::Instant::now() + Duration::from_millis(300);
            }
            () = tokio::time::sleep_until(deadline) => {
                timed_out = status.is_none();
                break;
            }
        }
    }
    Ok(Output { text: clip.text(), code: status.and_then(|s| s.code()), time: started.elapsed(), timed_out })
}

/// The start and the end of a long text.
#[derive(Default)]
struct Clip {
    start: Vec<u8>,
    end: VecDeque<u8>,
    dropped: usize,
}

impl Clip {
    fn push(&mut self, bytes: &[u8]) {
        let (first, rest) = bytes.split_at(bytes.len().min(KEEP - self.start.len()));
        self.start.extend(first);
        self.end.extend(rest);
        let extra = self.end.len().saturating_sub(KEEP);
        self.end.drain(..extra);
        self.dropped += extra;
    }

    fn text(self) -> String {
        let end = Vec::from(self.end);
        if self.dropped == 0 {
            return String::from_utf8_lossy(&[self.start, end].concat()).into_owned();
        }
        format!("{}\n\n[… {} bytes left out …]\n\n{}", String::from_utf8_lossy(&self.start), self.dropped, String::from_utf8_lossy(&end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn bash(script: &str, limit: u64) -> Output {
        let mut command = Command::new("/bin/bash");
        command.args(["-c", script]);
        run(command, None, Duration::from_millis(limit)).await.unwrap()
    }

    #[tokio::test]
    async fn keeps_both_streams_in_order() {
        let output = bash("echo a; echo b >&2; echo c; exit 3", 5000).await;
        assert_eq!((output.text.as_str(), output.code, output.timed_out), ("a\nb\nc\n", Some(3), false));
    }

    #[tokio::test]
    async fn stops_at_the_time_limit() {
        let output = bash("echo start; sleep 30", 300).await;
        assert!(output.timed_out && output.code.is_none() && output.time < Duration::from_secs(3));
        assert_eq!(output.text, "start\n");
    }

    #[tokio::test]
    async fn doesnt_wait_for_what_was_left_running() {
        let output = bash("sleep 30 & echo done", 20_000).await;
        assert!(output.time < Duration::from_secs(3) && output.code == Some(0));
    }

    #[tokio::test]
    async fn cuts_the_middle_out_of_long_output() {
        let output = bash("echo first; head -c 200000 /dev/zero | tr '\\0' x; echo; echo last", 10_000).await;
        assert!(output.text.starts_with("first") && output.text.ends_with("last\n") && output.text.contains("bytes left out"));
        assert!(output.text.len() < 2 * KEEP + 100);
    }

    #[tokio::test]
    async fn hides_the_api_key() {
        let mut command = Command::new("/bin/bash");
        command.args(["-c", "echo \"[$TENSORAI_API_KEY]\""]).env("TENSORAI_API_KEY", "secret");
        assert_eq!(run(command, None, Duration::from_secs(5)).await.unwrap().text, "[]\n");
    }
}
