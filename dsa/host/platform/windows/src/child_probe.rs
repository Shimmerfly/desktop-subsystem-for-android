//! Running this program again, briefly, to ask something of a driver stack.
//!
//! Some questions the window manager has to answer (which video formats the GPU decodes, which
//! cameras the computer has) load a driver stack and its DLLs to answer. A DLL loaded once
//! stays loaded, with its heap, for the life of the process, so the window manager asks a
//! child copy of itself instead: the child loads the stack, prints the answer and ends, and
//! its memory goes with it. The stack loads into the window manager only once the guest uses
//! the device.

/// What a child printed: its standard output and its standard error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChildOutput {
    pub stdout: String,
    pub stderr: String,
}

#[cfg(windows)]
pub use system::run_self;

#[cfg(windows)]
mod system {
    use std::io::Read;
    use std::time::Duration;

    use super::ChildOutput;
    use crate::background_process::{spawn, Background, Output};

    /// Runs this program with `args`, waits at most `timeout` for it to end, and returns what
    /// it printed. A child that takes longer is ended, and nothing it printed is used. The
    /// child starts in the background ([`crate::background_process`]), so the pointer does
    /// not turn busy while it runs.
    pub fn run_self(args: &[String], timeout: Duration) -> Result<ChildOutput, String> {
        let exe = std::env::current_exe().map_err(|e| format!("cannot find this program: {e}"))?;
        let mut child = spawn(&Background {
            args: args.to_vec(),
            output: Output::Capture,
            ..Background::new(exe)
        })
        .map_err(|e| format!("the child process did not start: {e}"))?;
        let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take())
        else {
            return Err("the child process has no output".into());
        };
        // Both pipes are drained while the child runs, so neither fills and stalls it.
        let out = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stdout.read_to_string(&mut text);
            text
        });
        let err = std::thread::spawn(move || {
            let mut text = String::new();
            let _ = stderr.read_to_string(&mut text);
            text
        });
        // The wait is on the process handle, which Windows signals when the child ends.
        match child.wait_for(Some(timeout)) {
            Ok(Some(_)) => {}
            _ => {
                let _ = child.kill();
                let _ = child.wait_for(None);
                return Err(format!(
                    "the child process did not finish in {} s",
                    timeout.as_secs()
                ));
            }
        }
        let stdout = out
            .join()
            .map_err(|_| "the child process's output was lost".to_string())?;
        let stderr = err.join().unwrap_or_default();
        Ok(ChildOutput { stdout, stderr })
    }
}
