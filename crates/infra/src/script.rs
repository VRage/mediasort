//! [`ScriptRunner`] on the system shell: PowerShell on Windows, `sh` elsewhere.

use std::process::{Command, Stdio};

use mediasort_application::ports::{PortError, ScriptRunner};

#[derive(Debug, Clone, Copy, Default)]
pub struct ShellScriptRunner;

impl ScriptRunner for ShellScriptRunner {
    fn run(&self, script: &str, env: &[(&str, String)]) -> Result<String, PortError> {
        let (mut command, temp) = shell(script)?;
        command
            .envs(env.iter().map(|(k, v)| (*k, v.as_str())))
            .stdin(Stdio::null());
        let output = command.output();
        if let Some(temp) = temp {
            let _ = std::fs::remove_file(temp);
        }
        let output = output.map_err(|e| PortError(format!("cannot start the shell: {e}")))?;
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.trim().is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(&stderr);
        }
        if output.status.success() {
            Ok(text)
        } else {
            let code = output
                .status
                .code()
                .map_or("killed".to_string(), |c| c.to_string());
            Err(PortError(format!("exit code {code}: {}", text.trim())))
        }
    }
}

/// PowerShell runs the script from a temporary .ps1 file (multi-line scripts, no quoting issues),
/// stops on the first error and writes UTF-8; no console window flashes up.
#[cfg(windows)]
fn shell(script: &str) -> Result<(Command, Option<std::path::PathBuf>), PortError> {
    use std::os::windows::process::CommandExt;
    use std::time::{SystemTime, UNIX_EPOCH};
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let path = std::env::temp_dir().join(format!(
        "mediasort-script-{}-{nanos}.ps1",
        std::process::id()
    ));
    // The BOM makes Windows PowerShell 5.1 read the file as UTF-8.
    let text = format!(
        "\u{feff}$ErrorActionPreference = 'Stop'\r\n\
         [Console]::OutputEncoding = [System.Text.Encoding]::UTF8\r\n\
         $OutputEncoding = [System.Text.Encoding]::UTF8\r\n{script}\r\n"
    );
    std::fs::write(&path, text)
        .map_err(|e| PortError(format!("cannot write {}: {e}", path.display())))?;
    let mut command = Command::new("powershell.exe");
    command
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
        ])
        .arg(&path)
        .creation_flags(CREATE_NO_WINDOW);
    Ok((command, Some(path)))
}

#[cfg(not(windows))]
fn shell(script: &str) -> Result<(Command, Option<std::path::PathBuf>), PortError> {
    let mut command = Command::new("sh");
    command.arg("-c").arg(script);
    Ok((command, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runs_scripts_with_environment_and_reports_failures() {
        let runner = ShellScriptRunner;
        let script = if cfg!(windows) {
            "Write-Output \"kind=$env:MEDIASORT_KIND\"\n($env:MEDIASORT_FILES -split \"`n\").Count"
        } else {
            "echo \"kind=$MEDIASORT_KIND\"\nprintf '%s\\n' \"$MEDIASORT_FILES\" | wc -l"
        };
        let out = runner
            .run(
                script,
                &[
                    ("MEDIASORT_KIND", "music".into()),
                    ("MEDIASORT_FILES", "a.mp3\nb – ü.mp3".into()),
                ],
            )
            .unwrap();
        let lines: Vec<&str> = out.lines().map(str::trim).collect();
        assert_eq!(lines, ["kind=music", "2"], "{out}");

        let err = runner.run("exit 3", &[]).unwrap_err();
        assert!(err.0.starts_with("exit code 3"), "{err}");
    }
}
