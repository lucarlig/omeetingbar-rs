//! The program behind the `OMeetingBar` plugin, which runs its `fetch`, `notify`
//! and `join` commands.

mod agenda;
mod cache;
mod config;
mod demo;
mod diagnose;
mod event;
mod feeds;
mod fetch;
mod google;
mod http;
mod ical;
mod inject;
mod join;
mod keyring;
mod lang;
mod login;
mod messages;
mod notify;
#[cfg(test)]
mod original_tests;
mod repeat;
mod text;
mod windows_zones;

use std::env;
use std::path::Path;
use std::process::ExitCode;

const HELP: &str = "\
Usage: omeetingbar COMMAND

  login [--client FILE]   sign in with Google in the default browser
  logout                  remove that login
  fetch [options]         read the calendars (fetch --help)
  agenda DATE [--refresh] print six weeks of Google Calendar as JSON
  join ID | --url URL     open a meeting
  notify                  send the notification described on stdin";

fn main() -> ExitCode {
    let mut args: Vec<String> =
        env::args_os().skip(1).map(|arg| arg.to_string_lossy().into_owned()).collect();
    let command = if args.is_empty() { String::new() } else { args.remove(0) };
    lang::choose("");
    let now = jiff::Timestamp::now().as_second();
    let result = match command.as_str() {
        "agenda" => return agenda::run(&args, now),
        "fetch" => return fetch::run(&args, now),
        "notify" => return notify::run(),
        "join" => return join::run(&args, now),
        "login" => match args.as_slice() {
            [] => login::login(None),
            [flag, file] if flag == "--client" => login::login(Some(Path::new(file))),
            _ => Err(HELP.into()),
        },
        "logout" => login::logout(),
        "" | "help" | "-h" | "--help" => {
            println!("{HELP}");
            Ok(())
        }
        _ => Err(HELP.into()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(problem) => {
            eprintln!("omeetingbar: {problem}");
            ExitCode::FAILURE
        }
    }
}
