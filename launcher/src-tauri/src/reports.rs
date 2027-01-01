//! Offline build: crash/manual report relay is completely disabled.

/// Whether this build can send reports. Always `false` in this offline build.
pub(crate) fn available() -> bool {
    false
}

/// Offline build: sending reports over the network is disabled.
#[tauri::command]
pub(crate) async fn send_report(_kind: String, _note: String, _report: String) -> Result<String, &'static str> {
    Err("report-failed")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_build_never_enables_remote_reports() {
        assert!(!available());
    }
}
