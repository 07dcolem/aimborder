//! Case-insensitive auto-rule matching. A pattern without `*` is a substring.
//! A pattern with `*` is a simple glob matched against the whole string.

use crate::config::AutoRule;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedWindow {
    pub class: String,
    pub title: String,
    pub process: String,
    pub cmdline: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservedProcess {
    pub comm: String,
    pub cmdline: String,
}

pub fn glob_match(pattern: &str, text: &str) -> bool {
    let pattern = pattern.trim().to_lowercase();
    let text = text.to_lowercase();
    if pattern.is_empty() {
        return false;
    }
    if !pattern.contains('*') {
        return text.contains(&pattern);
    }
    glob_full(&pattern, &text)
}

fn glob_full(pattern: &str, text: &str) -> bool {
    let pat = pattern.as_bytes();
    let txt = text.as_bytes();
    let mut pi = 0;
    let mut ti = 0;
    let mut star_p: Option<usize> = None;
    let mut star_t = 0;
    while ti < txt.len() {
        if pi < pat.len() && pat[pi] == txt[ti] {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == b'*' {
            star_p = Some(pi);
            star_t = ti;
            pi += 1;
        } else if let Some(saved) = star_p {
            star_t += 1;
            ti = star_t;
            pi = saved + 1;
        } else {
            return false;
        }
    }
    while pi < pat.len() && pat[pi] == b'*' {
        pi += 1;
    }
    pi == pat.len()
}

pub fn process_matches(pattern: &str, comm: &str, cmdline: &str) -> bool {
    if glob_match(pattern, comm) || glob_match(pattern, cmdline) {
        return true;
    }
    let argv0 = cmdline.split_whitespace().next().unwrap_or("");
    let base = std::path::Path::new(argv0)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    !base.is_empty() && glob_match(pattern, base)
}

fn window_fields_match(rule: &AutoRule, window: &ObservedWindow) -> bool {
    if let Some(class) = rule.window_class.as_deref() {
        if !glob_match(class, &window.class) {
            return false;
        }
    }
    if let Some(title) = rule.window_title.as_deref() {
        if !glob_match(title, &window.title) {
            return false;
        }
    }
    true
}

fn rule_has_window_field(rule: &AutoRule) -> bool {
    rule.window_class.is_some() || rule.window_title.is_some()
}

pub fn rule_matches(
    rule: &AutoRule,
    windows: &[ObservedWindow],
    processes: &[ObservedProcess],
) -> bool {
    let process_pattern = rule.process.as_deref();
    let wants_window = rule_has_window_field(rule);
    if !wants_window && process_pattern.is_none() {
        return false;
    }
    if wants_window {
        let windows_ok = windows
            .iter()
            .any(|window| window_fields_match(rule, window));
        if !windows_ok {
            return false;
        }
        if let Some(pattern) = process_pattern {
            let same_window = windows.iter().any(|window| {
                window_fields_match(rule, window)
                    && process_matches(pattern, &window.process, &window.cmdline)
            });
            let any_process = processes
                .iter()
                .any(|proc| process_matches(pattern, &proc.comm, &proc.cmdline));
            return same_window || any_process;
        }
        return true;
    }
    let pattern = process_pattern.unwrap_or("");
    processes
        .iter()
        .any(|proc| process_matches(pattern, &proc.comm, &proc.cmdline))
        || windows
            .iter()
            .any(|window| process_matches(pattern, &window.process, &window.cmdline))
}

pub fn first_match<'a>(
    rules: &'a [AutoRule],
    windows: &[ObservedWindow],
    processes: &[ObservedProcess],
) -> Option<&'a AutoRule> {
    rules
        .iter()
        .find(|rule| rule_matches(rule, windows, processes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(class: Option<&str>, title: Option<&str>, process: Option<&str>) -> AutoRule {
        AutoRule {
            name: "test".into(),
            window_class: class.map(str::to_string),
            window_title: title.map(str::to_string),
            process: process.map(str::to_string),
            profile: None,
            preset: None,
            delay_ms: None,
        }
    }

    fn window(class: &str, title: &str, process: &str, cmdline: &str) -> ObservedWindow {
        ObservedWindow {
            class: class.into(),
            title: title.into(),
            process: process.into(),
            cmdline: cmdline.into(),
        }
    }

    #[test]
    fn class_title_process_glob_and_case() {
        let retro = window(
            "retroarch",
            "RetroArch — Mario",
            "retroarch",
            "/usr/bin/retroarch",
        );
        assert!(rule_matches(
            &rule(Some("RetroArch"), None, None),
            std::slice::from_ref(&retro),
            &[]
        ));
        assert!(rule_matches(
            &rule(Some("retro*"), None, None),
            std::slice::from_ref(&retro),
            &[]
        ));
        assert!(rule_matches(
            &rule(None, Some("*Mario*"), None),
            std::slice::from_ref(&retro),
            &[]
        ));
        assert!(!rule_matches(
            &rule(None, Some("*Zelda*"), None),
            std::slice::from_ref(&retro),
            &[]
        ));
        assert!(rule_matches(
            &rule(Some("retroarch"), Some("mario"), None),
            std::slice::from_ref(&retro),
            &[]
        ));
        assert!(!rule_matches(
            &rule(Some("retroarch"), Some("zelda"), None),
            std::slice::from_ref(&retro),
            &[]
        ));
        let procs = vec![ObservedProcess {
            comm: "retroarch".into(),
            cmdline: "/usr/bin/retroarch --verbose".into(),
        }];
        assert!(rule_matches(&rule(None, None, Some("Retro*")), &[], &procs));
        assert!(rule_matches(
            &rule(None, None, Some("retroarch")),
            &[],
            &[ObservedProcess {
                comm: "something-long".into(),
                cmdline: "/usr/games/retroarch".into(),
            }]
        ));
        assert!(!rule_matches(
            &rule(None, None, Some("firefox")),
            std::slice::from_ref(&retro),
            &procs
        ));
        assert!(glob_match("arch", "RetroArch"));
        assert!(!glob_match("", "retroarch"));
        assert!(glob_match("*", "anything"));
        assert!(!rule_matches(&rule(None, None, None), &[retro], &procs));
    }
}
