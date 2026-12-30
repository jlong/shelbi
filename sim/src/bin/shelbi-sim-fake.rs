//! `shelbi-sim` over the pretend iOS devices in `$SHELBI_SIM_FAKE_DIR`. For tests.
//! Android's are run by the real code for them, over a pretend SDK, when
//! `ANDROID_HOME` names one in that folder. Never over a real one.

use std::process::ExitCode;
use std::sync::Arc;

use shelbi_sim::backend::{android::Android, fake, fake::Fake, Backend};

fn main() -> ExitCode {
    match Fake::from_env() {
        Ok(fake) => {
            let mut backends: Vec<Arc<dyn Backend>> = vec![Arc::new(fake)];
            if pretend_sdk() {
                backends.push(Arc::new(Android));
            }
            shelbi_sim::cli::main(backends)
        }
        Err(e) => {
            eprintln!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

fn pretend_sdk() -> bool {
    let path = |key| std::env::var_os(key).map(std::path::PathBuf::from);
    path(fake::DIR_ENV).zip(path("ANDROID_HOME")).is_some_and(|(fake, sdk)| sdk.starts_with(fake))
}
