use std::process::Command;

fn main() {
    println!("cargo:rerun-if-env-changed=DAILY_RECORD_BUILD_TIME");
    let build_time = std::env::var("DAILY_RECORD_BUILD_TIME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            Command::new("date")
                .arg("+%Y-%m-%d %H:%M")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rustc-env=DAILY_RECORD_BUILD_TIME={build_time}");
}
