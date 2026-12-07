use crate::{not_implemented, ShutdownResult};
use std::io::{Error, ErrorKind};
use std::process::Command;

fn run_cmd(cmd: &str, args: &[&str]) -> ShutdownResult {
    let status = Command::new(cmd).args(args).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::new(
            ErrorKind::Other,
            format!("{cmd} exited with status {status}"),
        ))
    }
}

pub fn shutdown() -> ShutdownResult {
    run_cmd("/sbin/shutdown", &["-p", "now"])
}

pub fn force_shutdown() -> ShutdownResult {
    run_cmd("/sbin/poweroff", &[])
}

pub fn reboot() -> ShutdownResult {
    run_cmd("/sbin/shutdown", &["-r", "now"])
}

pub fn force_reboot() -> ShutdownResult {
    run_cmd("/sbin/reboot", &[])
}

pub fn logout() -> ShutdownResult {
    not_implemented!()
}

pub fn force_logout() -> ShutdownResult {
    not_implemented!()
}

pub fn sleep() -> ShutdownResult {
    run_cmd("/usr/sbin/acpiconf", &["-s", "3"])
}

pub fn hibernate() -> ShutdownResult {
    not_implemented!()
}
