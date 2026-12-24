//! Remote shell command and SSH arguments for named PTY sessions.

use crate::escape::sh_single_quote;
use crate::registry::RemoteTarget;

/// The remote host has no `terminator-session`; the app opens plain SSH.
pub const EXIT_NO_KEEPER_SHELL: i32 = 42;

/// Attach to the named remote session, creating it if needed.
/// The keeper owns the PTY independently of this SSH connection.
pub fn bootstrap_command(target: &RemoteTarget) -> String {
    let name = sh_single_quote(&target.session_name);
    let title = sh_single_quote(if target.label.is_empty() {
        &target.session_name
    } else {
        &target.label
    });
    format!(
        "command -v terminator-session >/dev/null 2>&1 || exit {EXIT_NO_KEEPER_SHELL}\nexec terminator-session attach {name} --title {title}\n"
    )
}

pub fn remote_probe_command() -> &'static str {
    "command -v terminator-session || echo NO_SESSION_KEEPER"
}

/// True when an SSH host or user token cannot smuggle options (`-o...`),
/// `ssh://` URIs, path separators, or ASCII/Unicode whitespace or control
/// characters into `ssh` or remote shell invocations.
pub fn is_safe_ssh_token(value: &str) -> bool {
    !value.is_empty()
        && !value.starts_with('-')
        && !value.contains("://")
        && !value.contains('/')
        && !value
            .chars()
            .any(|ch| ch.is_control() || ch.is_whitespace())
}

/// Max byte length accepted for a remote keeper session name.
const MAX_SESSION_NAME_LEN: usize = 80;

/// Validate `target.host`, optional `target.user`, optional `target.port`, and
/// `target.session_name` against SSH option injection (`-oProxyCommand=...`),
/// user-smuggling `@`, zero ports, and unsafe keeper session names.
pub fn validate_target(target: &RemoteTarget) -> anyhow::Result<()> {
    if !is_safe_ssh_token(&target.host) || target.host.contains('@') {
        anyhow::bail!(
            "invalid ssh host {:?}: must be non-empty, not start with '-', and contain no '@', whitespace, or control characters",
            target.host
        );
    }
    if let Some(user) = target.user.as_deref() {
        if !user.is_empty() && (!is_safe_ssh_token(user) || user.contains('@')) {
            anyhow::bail!(
                "invalid ssh user {:?}: must not start with '-', contain '@', whitespace, or control characters",
                user
            );
        }
    }
    if target.port == Some(0) {
        anyhow::bail!("invalid ssh port 0: must be 1..=65535");
    }
    let sn = target.session_name.as_str();
    let valid_sn = !sn.is_empty()
        && sn.len() <= MAX_SESSION_NAME_LEN
        && !sn.starts_with('-')
        && sn
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid_sn {
        anyhow::bail!(
            "invalid remote session name {:?}: must be 1..={MAX_SESSION_NAME_LEN} chars of [a-z0-9-] and not start with '-'",
            sn
        );
    }
    Ok(())
}

/// SSH forces a PTY and detects connections that have stopped responding.
pub fn ssh_argv(target: &RemoteTarget, remote_cmd: Option<&str>) -> Vec<String> {
    let mut argv = vec![
        "ssh".to_string(),
        "-tt".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=15".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=3".to_string(),
        "-o".to_string(),
        "ConnectTimeout=10".to_string(),
        "-o".to_string(),
        "ExitOnForwardFailure=yes".to_string(),
        "-o".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
    ];
    if let Some(port) = target.port {
        argv.push("-p".to_string());
        argv.push(port.to_string());
    }
    // Terminate option parsing before the destination so a host or user
    // starting with '-' can never be interpreted as an ssh flag (e.g. -oProxyCommand).
    argv.push("--".to_string());
    argv.push(match &target.user {
        Some(user) if !user.is_empty() => format!("{user}@{}", target.host),
        _ => target.host.clone(),
    });
    if let Some(cmd) = remote_cmd {
        argv.push(cmd.to_string());
    }
    argv
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(session: &str) -> RemoteTarget {
        RemoteTarget {
            label: "release build".into(),
            host: "box.example.net".into(),
            user: Some("alice".into()),
            port: Some(2222),
            session_name: session.into(),
        }
    }

    #[test]
    fn bootstrap_uses_only_own_keeper() {
        let cmd = bootstrap_command(&target("work"));
        assert_eq!(cmd, "command -v terminator-session >/dev/null 2>&1 || exit 42\nexec terminator-session attach 'work' --title 'release build'\n");
    }

    #[test]
    fn bootstrap_quotes_name_and_title() {
        let mut t = target("w';echo bad");
        t.label = "it's working".into();
        let cmd = bootstrap_command(&t);
        assert!(cmd.contains("attach 'w'\\'';echo bad' --title 'it'\\''s working'"));
    }

    #[test]
    fn ssh_arguments_keep_remote_command_intact() {
        let argv = ssh_argv(&target("work"), Some("echo hi"));
        assert_eq!(argv.first().map(String::as_str), Some("ssh"));
        assert_eq!(argv.last().map(String::as_str), Some("echo hi"));
        let dash_pos = argv.iter().position(|a| a == "--").expect("end-of-options");
        assert_eq!(argv[dash_pos + 1], "alice@box.example.net");
        assert!(argv.contains(&"2222".to_string()));
    }

    #[test]
    fn validate_target_rejects_option_injection_and_control_chars() {
        assert!(validate_target(&target("work")).is_ok());

        for bad_host in [
            "",
            "-oProxyCommand=id",
            "-Jjump",
            "host name",
            "host\u{00a0}name",
            "host\u{0085}name",
            "host\nname",
            "host\0name",
            "evil@box.example.net",
            "ssh://evil.example.net",
            "host/path",
        ] {
            let mut t = target("work");
            t.host = bad_host.into();
            assert!(validate_target(&t).is_err(), "host {bad_host:?} must fail");
        }
        // IPv6 literals remain valid.
        let mut ipv6 = target("work");
        ipv6.host = "2001:db8::1".into();
        assert!(validate_target(&ipv6).is_ok());
        for bad_user in ["-oProxyCommand=id", "a b", "a\tb", "a@b", "a\nb"] {
            let mut t = target("work");
            t.user = Some(bad_user.into());
            assert!(validate_target(&t).is_err(), "user {bad_user:?} must fail");
        }
        let mut zero_port = target("work");
        zero_port.port = Some(0);
        assert!(validate_target(&zero_port).is_err(), "port 0 must fail");
        for bad_sess in ["", "-bad", "UPPER", "has space", "a/b", &"a".repeat(81)] {
            let t = target(bad_sess);
            assert!(
                validate_target(&t).is_err(),
                "session {bad_sess:?} must fail"
            );
        }
        // Empty user means "let ssh decide", so it stays valid.
        let mut empty_user = target("work");
        empty_user.user = Some(String::new());
        assert!(validate_target(&empty_user).is_ok());
    }
}
