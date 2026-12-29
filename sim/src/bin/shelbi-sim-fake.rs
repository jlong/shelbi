//! `shelbi-sim` over the pretend devices in `$SHELBI_SIM_FAKE_DIR`. For tests.

use std::process::ExitCode;
use std::sync::Arc;

use shelbi_sim::backend::fake::Fake;

fn main() -> ExitCode {
    match Fake::from_env() {
        Ok(fake) => shelbi_sim::cli::main(vec![Arc::new(fake)]),
        Err(e) => {
            eprintln!("{e:#}");
            ExitCode::FAILURE
        }
    }
}
