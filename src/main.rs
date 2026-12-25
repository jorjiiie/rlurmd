mod client;
mod commands;
mod daemon;
mod model;
mod monitor;
mod paths;
mod protocol;

fn main() -> anyhow::Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("__sample")) {
        return daemon::instrumentation::worker();
    }
    commands::run()
}
