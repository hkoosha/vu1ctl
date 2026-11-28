//! Child commands in their own process group, killed as a whole: a wrapper
//! script's children would keep the pipes open otherwise.
use std::io;
use std::os::unix::process::CommandExt;
use std::process::{
    Child,
    Command,
    ExitStatus,
    Stdio,
};

use crate::os::{
    ProcessTree,
    Spawned,
};

/// The child, leader of the process group created for it.
struct Group(Child);
impl ProcessTree for Group {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.0.try_wait()
    }
    fn kill_tree(&mut self) {
        if let Ok(pid) = i32::try_from(self.0.id()) {
            // SAFETY: plain syscall on the process group created for this
            // child by `process_group(0)`.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Spawns `command` with null stdin and piped output as the leader of a new
/// process group.
pub(in crate::os) fn spawn_tree(mut command: Command) -> io::Result<Spawned> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    Ok(Spawned {
        tree: Box::new(Group(child)),
        stdout,
        stderr,
    })
}
