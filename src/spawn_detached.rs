use std::{io, process};

fn without_stdio(command: &mut process::Command) -> &mut process::Command {
    command
        .stdin(process::Stdio::null())
        .stdout(process::Stdio::null())
        .stderr(process::Stdio::null())
}

/// Starts `command` in a session of its own, so that it goes on after Astrofarer has ended. The
/// caller has to wait for the child: until then it stays in the process table when it has ended.
pub fn spawn_in_own_session(command: &mut process::Command) -> io::Result<process::Child> {
    use std::os::unix::process::CommandExt as _;

    without_stdio(command);
    // SAFETY: setsid may be called between fork and exec
    unsafe {
        command.pre_exec(|| match libc::setsid() {
            -1 => Err(io::Error::last_os_error()),
            _ => Ok(()),
        });
    }
    command.spawn()
}

// This code is from the open crate and retains its MIT license.
pub fn spawn_detached(command: &mut process::Command) -> io::Result<()> {
    without_stdio(command);

    unsafe {
        use std::os::unix::process::CommandExt as _;

        command
            .pre_exec(move || {
                match libc::fork() {
                    -1 => return Err(io::Error::last_os_error()),
                    0 => (),
                    _ => libc::_exit(0),
                }

                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }

                Ok(())
            })
            .spawn()?
            .wait()
            .map(|_| ())
    }
}
