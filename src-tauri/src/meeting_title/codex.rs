//! A short-lived Codex CLI session, independent of the user's coding workspace.
use super::{excerpt, parse_answer, Recap, CODEX_MODEL, INSTRUCTIONS};
use std::env;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::time::timeout;

const SCHEMA: &str = r#"{
    "type":"object", "additionalProperties":false, "required":["title","summary"],
    "properties":{
        "title":{"type":"string"},
        "summary":{"type":"array","items":{"type":"string"},"minItems":3,"maxItems":3}
    }
}"#;

fn executable() -> Option<PathBuf> {
    // Finder launches typically omit Homebrew and the user's shell PATH.
    let mut paths = Vec::new();
    #[cfg(target_os="macos")]
    paths.extend([
        PathBuf::from("/opt/homebrew/bin/codex"),
        PathBuf::from("/usr/local/bin/codex"),
        PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex"),
        PathBuf::from("/Applications/Codex.app/Contents/Resources/codex"),
    ]);
    if let Some(home) = env::var_os("HOME") {
        paths.push(PathBuf::from(home).join(".local/bin/codex"));
    }
    if let Some(path) = env::var_os("PATH") {
        paths.extend(
            env::split_paths(&path)
                .map(|dir| dir.join(format!("codex{}", env::consts::EXE_SUFFIX))),
        );
    }
    paths.into_iter().find(|p| p.is_absolute() && p.is_file())
}

fn command(cli: &Path, dir: &Path) -> Command {
    let mut cmd = Command::new(cli);
    cmd.current_dir(dir)
        .env_clear()
        .kill_on_drop(true)
        .stdin(Stdio::null());
    // Codex reads its own ChatGPT login. Do not forward any application or API keys.
    for name in [
        "HOME",
        "USER",
        "CODEX_HOME",
        "TMPDIR",
        "USERPROFILE",
        "SYSTEMROOT",
        "LOCALAPPDATA",
    ] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    #[cfg(unix)]
    {
        let mut dirs = vec![
            PathBuf::from("/usr/bin"),
            PathBuf::from("/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ];
        dirs.extend(cli.parent().map(Path::to_path_buf));
        if let Ok(path) = env::join_paths(dirs) {
            cmd.env("PATH", path);
        }
    }
    #[cfg(windows)]
    cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    cmd
}

async fn logged_in(cli: &Path, dir: &Path) -> bool {
    let mut cmd = command(cli, dir);
    cmd.args(["login", "status"]);
    let Ok(Ok(output)) = timeout(Duration::from_secs(5), cmd.output()).await else {
        return false;
    };
    output.status.success()
        && [&output.stderr, &output.stdout].iter().any(|buf| {
            String::from_utf8_lossy(buf)
                .lines()
                .any(|line| line.trim() == "Logged in using ChatGPT")
        })
}

pub(super) async fn check_login() -> Result<(), String> {
    let cli = executable().ok_or("Install Codex CLI and sign in with ChatGPT to enable Codex.")?;
    let dir = tempfile::tempdir().map_err(|_| "Couldn't prepare Codex.")?;
    if !logged_in(&cli, dir.path()).await {
        return Err("Update Codex CLI and run codex login to sign in with ChatGPT.".into());
    }
    Ok(())
}

pub(super) async fn generate(transcript: &str) -> Option<Recap> {
    timeout(Duration::from_secs(60), run(&executable()?, transcript))
        .await
        .ok()?
}

// The npm launcher can outlive its parent task together with the native binary.
// Cancel the whole group when a recording is deleted or the request times out.
#[cfg(target_os = "macos")]
struct ProcessGroup(Option<u32>);

#[cfg(target_os = "macos")]
impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Some(id) = self.0 {
            // SAFETY: the command below creates a new process group led by this child.
            unsafe {
                libc::killpg(id as i32, libc::SIGKILL);
            }
        }
    }
}

async fn run(cli: &Path, transcript: &str) -> Option<Recap> {
    let dir = tempfile::tempdir().ok()?;
    if !logged_in(cli, dir.path()).await {
        return None;
    }
    std::fs::write(dir.path().join("recap.json"), SCHEMA).ok()?;
    let mut cmd = command(cli, dir.path());
    cmd.args([
        "exec",
        "--model",
        CODEX_MODEL,
        "--ephemeral",
        "--ignore-user-config",
        "--skip-git-repo-check",
        "--no-subagents",
        "--sandbox",
        "read-only",
        "-c",
        "approval_policy=\"never\"",
        "-c",
        "web_search=\"disabled\"",
        "-c",
        "project_doc_max_bytes=0",
        "-c",
        "forced_login_method=\"chatgpt\"",
        "--disable",
        "shell_tool",
        "--disable",
        "unified_exec",
        "--disable",
        "apps",
        "--disable",
        "plugins",
        "--disable",
        "hooks",
        "--disable",
        "memories",
        "--output-schema",
        "recap.json",
        "--color",
        "never",
        "-",
    ])
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
    #[cfg(target_os = "macos")]
    cmd.process_group(0);
    let mut child = cmd.spawn().ok()?;
    #[cfg(target_os = "macos")]
    let mut group = ProcessGroup(child.id());
    // Keep excerpts off the command line and out of logs and temporary files.
    let text = serde_json::to_string(&excerpt(transcript)).ok()?;
    let input =
        format!("{INSTRUCTIONS}\nDo not use tools. Transcript excerpts (JSON string):\n{text}");
    child.stdin.take()?.write_all(input.as_bytes()).await.ok()?;
    let mut answer = String::new();
    child
        .stdout
        .take()?
        .take(65537)
        .read_to_string(&mut answer)
        .await
        .ok()?;
    if answer.len() > 65536 {
        return None;
    }
    let status = child.wait().await.ok()?;
    #[cfg(target_os = "macos")]
    {
        group.0 = None;
    }
    if !status.success() {
        return None;
    }
    parse_answer(&answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn stub(dir: &Path, script: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("codex");
        std::fs::write(&path, format!("#!/bin/sh\nset -eu\n{script}")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cli_requires_chatgpt_and_reads_only_validated_stdout() {
        let dir = tempfile::tempdir().unwrap();
        let cli = stub(
            dir.path(),
            r#"
            if [ "$1" = login ]; then
                echo 'Logged in using ChatGPT' >&2
                exit 0
            fi
            [ "$1 $2 $3" = "exec --model gpt-6-luna" ]
            case "$*" in *fixture*) exit 2;; esac
            [ -f recap.json ]
            grep -q 'fixture' || exit 3
            echo 'unrelated diagnostic' >&2
            echo '{"title":"Studio schedule review","summary":["We met.","We booked Monday.","Lee will call."]}'
        "#,
        );
        let answer = run(&cli, "fixture").await.unwrap();
        assert_eq!(answer.title, "Studio schedule review");
        assert_eq!(answer.summary, "We met. We booked Monday. Lee will call.");
        let cli = stub(
            dir.path(),
            r#"
            if [ "$1" = login ]; then echo 'Logged in using an API key' >&2; exit 0; fi
            touch "$(dirname "$0")/sent"
        "#,
        );
        assert!(run(&cli, "fixture").await.is_none());
        assert!(!dir.path().join("sent").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reject_truncated_nonzero_or_oversized_cli_output() {
        let dir = tempfile::tempdir().unwrap();
        for output in [
            r#"echo '{"title":"Review","summary":["One.","Two."]}'"#,
            r#"echo '{"title":"Review","summary":["One.","Two.","Three."]}'; exit 1"#,
            r#"printf '%70000s' ' '; echo '{"title":"Review","summary":["One.","Two.","Three."]}'"#,
        ] {
            let cli = stub(dir.path(), &format!(
                "if [ \"$1\" = login ]; then echo 'Logged in using ChatGPT' >&2; exit 0; fi\ncat >/dev/null\n{output}"
            ));
            assert!(run(&cli, "fixture").await.is_none());
        }
    }

    #[tokio::test]
    #[ignore = "uses a live ChatGPT login and Codex allowance with synthetic text"]
    async fn synthetic_codex_recap() {
        check_login().await.unwrap();
        let recap = generate(concat!(
            "Me: Today we reviewed the studio schedule. ",
            "Them: Studio B is booked for Monday morning. ",
            "Me: Nina will send the door code on Sunday."
        ))
        .await
        .unwrap();
        assert!(!recap.title.is_empty());
        assert!(recap.summary.contains("Nina") || recap.summary.contains("Monday"));
    }
}
