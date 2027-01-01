//! The scheduled task definition written by `sshr host install` on Windows.

use std::path::Path;

use sshr_host::install::{render_task_xml, task_name};

const SID: &str = "S-1-5-21-1004336348-1177238915-682003330-1001";

fn render() -> String {
    render_task_xml(Path::new(r"C:\Users\A & <B>\AppData\Local\Programs\SSHRemote\SSHRemote.exe"), &["host", "serve"], SID)
}

/// Text of the only `<tag>` element, or of the one inside `parent`.
fn element<'a>(xml: &'a str, parent: &str, tag: &str) -> &'a str {
    let scope = match xml.split_once(&format!("<{parent}")) {
        Some((_, rest)) => rest.split_once(&format!("</{parent}>")).expect("parent closed").0,
        None => panic!("no <{parent}> in {xml}"),
    };
    assert_eq!(scope.matches(&format!("<{tag}>")).count(), 1, "<{tag}> in <{parent}>: {xml}");
    let (_, rest) = scope.split_once(&format!("<{tag}>")).unwrap();
    rest.split_once(&format!("</{tag}>")).expect("tag closed").0
}

#[test]
fn command_is_escaped_and_arguments_keep_their_order() {
    let xml = render();
    assert_eq!(
        element(&xml, "Exec", "Command"),
        r"C:\Users\A &amp; &lt;B&gt;\AppData\Local\Programs\SSHRemote\SSHRemote.exe"
    );
    assert_eq!(element(&xml, "Exec", "Arguments"), "host serve");
    let spaced = render_task_xml(Path::new(r"C:\x\sshr-host.exe"), &["serve", "a \"b\""], SID);
    assert_eq!(element(&spaced, "Exec", "Arguments"), r#"serve &quot;a \&quot;b\&quot;&quot;"#);
}

#[test]
fn starts_at_the_users_logon_with_normal_rights() {
    let xml = render();
    assert_eq!(element(&xml, "LogonTrigger", "UserId"), SID);
    assert_eq!(element(&xml, "LogonTrigger", "Enabled"), "true");
    assert_eq!(element(&xml, "Principal", "UserId"), SID);
    assert_eq!(element(&xml, "Principal", "LogonType"), "InteractiveToken");
    assert_eq!(element(&xml, "Principal", "RunLevel"), "HighestAvailable");
}

#[test]
fn keeps_running_and_restarts_after_failure() {
    let xml = render();
    assert_eq!(element(&xml, "Settings", "ExecutionTimeLimit"), "PT0S");
    assert_eq!(element(&xml, "Settings", "MultipleInstancesPolicy"), "IgnoreNew");
    assert_eq!(element(&xml, "Settings", "DisallowStartIfOnBatteries"), "false");
    assert_eq!(element(&xml, "Settings", "StopIfGoingOnBatteries"), "false");
    assert_eq!(element(&xml, "Settings", "Hidden"), "true");
    assert_eq!(element(&xml, "Settings", "Priority"), "4");
    assert_eq!(element(&xml, "RestartOnFailure", "Interval"), "PT1M");
    assert_eq!(element(&xml, "RestartOnFailure", "Count"), "999");
}

#[test]
fn rechecks_every_five_minutes_forever() {
    let xml = render();
    assert_eq!(element(&xml, "TimeTrigger", "Enabled"), "true");
    assert_eq!(element(&xml, "TimeTrigger", "StartBoundary"), "2000-01-01T00:00:00");
    assert_eq!(element(&xml, "Repetition", "Interval"), "PT5M");
    // No <Duration>: the repetition never ends.
    assert!(!element(&xml, "TimeTrigger", "Repetition").is_empty());
    assert!(!xml.contains("<Duration>"), "{xml}");
}

#[test]
fn declares_utf16_and_the_task_schema() {
    let xml = render();
    assert!(xml.starts_with(r#"<?xml version="1.0" encoding="UTF-16"?>"#), "{xml}");
    assert!(xml.contains(r#"<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">"#));
    assert!(xml.trim_end().ends_with("</Task>"));
}

#[test]
fn task_name_includes_the_user() {
    assert_eq!(task_name("张三"), "SSHRemote Host (张三)");
}
