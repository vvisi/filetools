#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

fn main() {
    #[cfg(windows)]
    if std::env::args()
        .skip(1)
        .any(|argument| argument == "--filetools-bootstrap-aws-cli")
    {
        std::process::exit(filetools_desktop_lib::bootstrap_aws_cli());
    }
    filetools_desktop_lib::run();
}
