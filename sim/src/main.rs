use std::process::ExitCode;
use std::sync::Arc;

use shelbi_sim::backend::{android::Android, ios::Ios};

fn main() -> ExitCode {
    shelbi_sim::cli::main(vec![Arc::new(Ios), Arc::new(Android)])
}
