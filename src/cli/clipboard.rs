//! Safe, zero-shell OS clipboard helper.
//!
//! Content is always written to the helper process's stdin over a pipe. It is
//! never passed as a command-line argument and no shell is spawned, so
//! arbitrary Markdown (quotes, `$`, backticks, newlines) cannot be
//! interpreted by a shell.

use anyhow::{anyhow, bail, Result};
use std::io::Write;
use std::process::{Command, Stdio};

fn pipe_to_command(program: &str, args: &[&str], bytes: &[u8]) -> Result<()> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| anyhow!("could not start clipboard helper `{program}`: {e}"))?;
    {
        let stdin = child
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("clipboard helper `{program}` has no stdin pipe"))?;
        stdin.write_all(bytes)?;
        stdin.flush()?;
    }
    // Dropping the child's stdin handle closes the pipe so the helper exits.
    drop(child.stdin.take());
    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "clipboard helper `{program}` exited with {}: {}",
            output.status,
            stderr.trim()
        );
    }
    Ok(())
}

/// Copy UTF-8 text to the operating system clipboard.
///
/// Windows: `clip`. macOS: `pbcopy`. Linux: first available of `wl-copy`,
/// `xclip -selection clipboard`, `xsel --clipboard --input`.
pub fn copy_to_clipboard(text: &str) -> Result<()> {
    let bytes = text.as_bytes();
    #[cfg(target_os = "windows")]
    {
        pipe_to_command("clip", &[], bytes)
    }
    #[cfg(target_os = "macos")]
    {
        pipe_to_command("pbcopy", &[], bytes)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let candidates: [(&str, &[&str]); 3] = [
            ("wl-copy", &[]),
            ("xclip", &["-selection", "clipboard"]),
            ("xsel", &["--clipboard", "--input"]),
        ];
        let mut last_error: Option<String> = None;
        for (program, args) in candidates {
            match pipe_to_command(program, args, bytes) {
                Ok(()) => return Ok(()),
                Err(err) => last_error = Some(err.to_string()),
            }
        }
        Err(anyhow!(
            "no working clipboard helper found (tried wl-copy, xclip, xsel): {}",
            last_error.unwrap_or_else(|| "unknown error".to_string())
        ))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos", unix)))]
    {
        let _ = bytes;
        bail!("clipboard is not supported on this platform")
    }
}
