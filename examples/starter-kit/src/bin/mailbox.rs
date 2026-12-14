//! Local development mailbox inspector CLI.
//!
//! Reads the JSONL mailbox written by `DeliverAccountMail` without exposing any public web inbox.

use std::{env, path::PathBuf, process};

use starter_kit::mail::{clear_mailbox_file, read_mailbox_file};

const DEFAULT_MAILBOX_PATH: &str = "starter_kit_mailbox.jsonl";

fn print_help() {
    println!(
        "starter-kit-mailbox — inspect local development account emails\n\n\
         USAGE:\n\
         \tstarter-kit-mailbox [OPTIONS]\n\n\
         OPTIONS:\n\
         \t--path <FILE>     Mailbox JSONL path (default: {DEFAULT_MAILBOX_PATH})\n\
         \t--to <EMAIL>      Filter messages sent to this email address\n\
         \t--latest          Print only the most recent matching message\n\
         \t--links           Print only the action URL(s) of matching message(s)\n\
         \t--clear           Remove the local mailbox file\n\
         \t-h, --help        Show this help text"
    );
}

fn main() {
    let mut path = PathBuf::from(DEFAULT_MAILBOX_PATH);
    let mut filter_to: Option<String> = None;
    let mut latest = false;
    let mut links_only = false;
    let mut clear = false;

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_help();
                return;
            }
            "--path" => {
                let Some(val) = args.next() else {
                    eprintln!("error: --path requires a file path");
                    process::exit(2);
                };
                path = PathBuf::from(val);
            }
            "--to" => {
                let Some(val) = args.next() else {
                    eprintln!("error: --to requires an email address");
                    process::exit(2);
                };
                filter_to = Some(starter_kit::normalize_email(&val));
            }
            "--latest" => latest = true,
            "--links" => links_only = true,
            "--clear" => clear = true,
            other => {
                eprintln!("error: unrecognized option '{other}' (try --help)");
                process::exit(2);
            }
        }
    }

    if clear {
        if let Err(err) = clear_mailbox_file(&path) {
            eprintln!("error: failed to clear {}: {err}", path.display());
            process::exit(1);
        }
        println!("Cleared local mailbox: {}", path.display());
        return;
    }

    let mut messages = match read_mailbox_file(&path) {
        Ok(msgs) => msgs,
        Err(err) => {
            eprintln!("error: failed to read {}: {err}", path.display());
            process::exit(1);
        }
    };

    if let Some(target) = &filter_to {
        messages.retain(|msg| starter_kit::normalize_email(&msg.to) == *target);
    }

    if messages.is_empty() {
        if !links_only {
            println!("No messages in {}", path.display());
        }
        return;
    }

    if latest && let Some(last) = messages.pop() {
        messages = vec![last];
    }

    for (idx, msg) in messages.iter().enumerate() {
        if links_only {
            println!("{}", msg.action_url);
            continue;
        }
        if idx > 0 {
            println!("------------------------------------------------------------");
        }
        println!("To:        {}", msg.to);
        println!("From:      {}", msg.from);
        println!("Subject:   {}", msg.subject);
        println!("Purpose:   {}", msg.purpose);
        println!("Delivered: {}", msg.delivered_at);
        println!("Expires:   {}", msg.expires_at);
        println!("Action:    {}", msg.action_url);
        println!("\n{}", msg.text_body.trim_end());
    }
}
