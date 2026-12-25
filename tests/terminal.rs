#![cfg(target_os = "linux")]

use std::{
    ffi::CStr,
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::fd::{AsRawFd, FromRawFd},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

fn open_terminal() -> io::Result<(File, File)> {
    // SAFETY: posix_openpt has no pointer arguments and returns an owned descriptor on success.
    let fd = unsafe { libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd is valid and was opened solely for this File.
    let master = unsafe { File::from_raw_fd(fd) };
    let mut slave_name = [0; 128];
    // SAFETY: master owns fd and slave_name is writable for the supplied length.
    let status = unsafe {
        if libc::grantpt(fd) != 0 || libc::unlockpt(fd) != 0 {
            return Err(io::Error::last_os_error());
        }
        libc::ptsname_r(fd, slave_name.as_mut_ptr(), slave_name.len())
    };
    if status != 0 {
        return Err(io::Error::from_raw_os_error(status));
    }
    // SAFETY: successful ptsname_r writes a NUL-terminated path.
    let path = unsafe { CStr::from_ptr(slave_name.as_ptr()) };
    let slave = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path.to_str().map_err(io::Error::other)?)?;
    let size = libc::winsize {
        ws_row: 30,
        ws_col: 100,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: the slave descriptor is valid and the ioctl reads the supplied winsize.
    if unsafe { libc::ioctl(slave.as_raw_fd(), libc::TIOCSWINSZ, &size) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((master, slave))
}

fn wait_for_output(master: &mut File, marker: &[u8]) -> io::Result<()> {
    let mut output = Vec::new();
    let mut buffer = [0; 8192];
    let mut fd = libc::pollfd {
        fd: master.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        // SAFETY: fd refers to master and is valid for this bounded call.
        match unsafe { libc::poll(&mut fd, 1, 100) } {
            0 => continue,
            -1 => {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            _ => {}
        }
        let count = master.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        output.extend_from_slice(&buffer[..count]);
        if output.windows(marker.len()).any(|part| part == marker) {
            return Ok(());
        }
    }
    Err(io::Error::other(
        "the terminal did not render the expected output",
    ))
}

#[test]
fn closing_the_terminal_stops_the_client_even_without_a_signal() -> io::Result<()> {
    let (mut master, slave) = open_terminal()?;
    let directory = tempfile::tempdir()?;
    let mut client = Command::new(env!("CARGO_BIN_EXE_dbstride"))
        .args(["--config"])
        .arg(directory.path().join("connections.toml"))
        .env("TERM", "xterm-256color")
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .spawn()?;

    let result = (|| {
        wait_for_output(&mut master, b"dbstride")?;
        master.write_all(b"\x1bOP")?; // F1 opens the shortcut dialog.
        wait_for_output(&mut master, b"Ctrl+C")?;
        drop(master);
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            if let Some(status) = client.try_wait()? {
                return if status.success() {
                    Ok(())
                } else {
                    Err(io::Error::other(format!("client exited with {status}")))
                };
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        Err(io::Error::other(
            "client stayed alive after its terminal closed",
        ))
    })();
    if result.is_err() {
        let _ = client.kill();
        let _ = client.wait();
    }
    result
}
