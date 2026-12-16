//! `shelbi __tailnet-lease`: what a hub runs on a machine over SSH to turn its
//! Tailscale SSH server on or off, so that the machine undoes it by itself when
//! nobody can sign in afterwards. All of it is [`shelbi_state::tailnet::lease`].
//! Each prints one line of JSON.

use anyhow::{Context, Result};
use clap::Subcommand;
use serde::de::DeserializeOwned;
use serde::Serialize;
use shelbi_state::tailnet::lease::{self, Passed, Request};

#[derive(Debug, Subcommand)]
pub enum LeaseCmd {
    /// Say what this machine is. Changes nothing.
    Look,
    /// Check that the change can be undone here, and leave what undoes it.
    /// Reads the request on stdin. Changes nothing yet.
    Start,
    /// Be what undoes it. `start` runs this.
    Hold,
    /// Pass the word on stdin on to it.
    Say,
}

pub fn run(cmd: LeaseCmd) -> Result<()> {
    match cmd {
        LeaseCmd::Look => print(&lease::look()),
        LeaseCmd::Start => {
            let request: Request = read()?;
            print(&lease::start(&request, &std::env::current_exe()?))
        }
        LeaseCmd::Hold => Ok(lease::hold(std::io::stdin().lock())?),
        LeaseCmd::Say => {
            let passed: Passed = read()?;
            let word = passed.message.word;
            print(&lease::say(passed.address, &passed.message, lease::deadline_for(word))?)
        }
    }
}

fn read<T: DeserializeOwned>() -> Result<T> {
    serde_json::from_reader(std::io::stdin().lock()).context("only another computer's Shelbi runs this")
}

fn print(answer: &impl Serialize) -> Result<()> {
    println!("{}", serde_json::to_string(answer)?);
    Ok(())
}
