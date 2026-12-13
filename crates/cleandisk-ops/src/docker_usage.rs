use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize, Serialize)]
pub struct DockerUsage {
    #[serde(rename(deserialize = "Type"))]
    pub category: String,
    #[serde(rename(deserialize = "TotalCount"))]
    pub count: String,
    #[serde(rename(deserialize = "Active"))]
    pub active: String,
    #[serde(rename(deserialize = "Size"))]
    pub size: String,
}

#[cfg(any(windows, test))]
fn parse_usage(stdout: &[u8]) -> Result<Vec<DockerUsage>, String> {
    let raw = std::str::from_utf8(stdout).map_err(|_| "Unexpected Docker output encoding")?;
    let rows: Vec<DockerUsage> = raw
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()
        .map_err(|_| "Unsupported Docker disk-usage report")?;
    if rows.is_empty() {
        return Err("Docker returned no disk-usage categories".into());
    }
    Ok(rows)
}

#[cfg(windows)]
pub fn inspect_local_docker_usage() -> Result<Vec<DockerUsage>, String> {
    use cleandisk_core::reparse::has_plain_cleanup_ancestry;
    use std::io::Read;
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if cleandisk_core::is_elevated() {
        return Err("docker_standard_user_only".into());
    }
    let program = [
        ("ProgramFiles", r"Docker\Docker\resources\bin\docker.exe"),
        (
            "LOCALAPPDATA",
            r"Programs\DockerDesktop\resources\bin\docker.exe",
        ),
    ]
    .into_iter()
    .filter_map(|(var, suffix)| std::env::var_os(var).map(|root| PathBuf::from(root).join(suffix)))
    .find(|path| {
        !cleandisk_core::is_network_path(&path.to_string_lossy())
            && has_plain_cleanup_ancestry(path)
            && path.is_file()
    })
    .ok_or("docker_not_found")?;

    // Use the local Docker Desktop Linux engine, independently of the selected CLI context.
    let mut child = Command::new(program)
        .current_dir(
            std::env::var_os("SystemRoot")
                .map(PathBuf::from)
                .ok_or("docker_unavailable")?,
        )
        .args([
            "--host",
            "npipe:////./pipe/dockerDesktopLinuxEngine",
            "system",
            "df",
            "--format",
            "{{json .}}",
        ])
        .env_remove("DOCKER_HOST")
        .env_remove("DOCKER_CONTEXT")
        .env_remove("DOCKER_TLS_VERIFY")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|_| "docker_unavailable")?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = stdout
            .take(128 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = tx.send(read);
    });
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err("docker_unavailable".into()),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(25)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("docker_timeout".into());
            }
        }
    }
    let bytes = rx
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .map_err(|_| "docker_timeout")?
        .map_err(|_| "docker_unavailable")?;
    if bytes.len() > 128 * 1024 {
        return Err("docker_report_too_large".into());
    }
    parse_usage(&bytes)
}

#[cfg(not(windows))]
pub fn inspect_local_docker_usage() -> Result<Vec<DockerUsage>, String> {
    Err("docker_not_found".into())
}

#[cfg(test)]
#[test]
fn parses_docker_disk_usage_categories() {
    let output = br#"{"Type":"Images","TotalCount":"5","Active":"2","Size":"4.16GB","Reclaimable":"1.1GB (26%)"}
{"Type":"Local Volumes","TotalCount":"3","Active":"1","Size":"23GB"}
{"Type":"Build Cache","TotalCount":"2","Active":"0","Size":"800MB"}"#;
    let rows = parse_usage(output).unwrap();
    assert_eq!(
        (rows[0].category.as_str(), rows[0].size.as_str()),
        ("Images", "4.16GB")
    );
    assert_eq!(rows[1].active, "1");
    assert_eq!(rows[2].category, "Build Cache");
    assert!(parse_usage(b"[]").is_err());
}
