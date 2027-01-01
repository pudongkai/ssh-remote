//! Claude sessions that run elsewhere on the host.

use std::time::Duration;

use sshr_proto::term::client::TAKE_OVER_WAIT;
use sshr_proto::term::{ExternalSession, ExternalStatus, ProgressItem, ProgressKind, ProgressState};

use super::*;

fn process(pid: u32) -> ExternalProcess {
    ExternalProcess { pid, started_at: 1 }
}

fn external(pid: u32, title: &str) -> ExternalSession {
    ExternalSession {
        process: process(pid),
        claude_session_id: format!("claude-{pid}"),
        title: title.into(),
        cwd: "/Users/me/demo".into(),
        app: "cli".into(),
        status: ExternalStatus::Idle,
        active_session: None,
        take_over_blocked: None,
    }
}

fn progress(pid: u32, reset: bool, state: ProgressState, texts: &[&str]) -> TermMessage {
    let item = |text: &&str| ProgressItem { at: 0, kind: ProgressKind::Assistant, text: text.to_string() };
    TermMessage::Progress { process: process(pid), reset, state, items: texts.iter().map(item).collect() }
}

fn history(claude_session_id: &str, title: &str) -> HistoryItem {
    HistoryItem {
        claude_session_id: claude_session_id.into(),
        cwd: "/Users/me/demo".into(),
        title: title.into(),
        updated_at: 0,
        active_session: None,
    }
}

impl Window {
    fn connect_to_new_host(&mut self) {
        self.connect_to(&TermHelloAck::tagged_version("0.4.1"));
    }

    /// Session 1 on screen, 7 and 8 elsewhere.
    fn with_external() -> Window {
        let mut window = Window::with_session();
        window.connect_to_new_host();
        window.message(TermMessage::Sessions(vec![session(1, SessionState::Running)]));
        window.message(TermMessage::ExternalSessions(vec![external(7, "修复登录"), external(8, "写文档")]));
        window.frame(Vec::new());
        window.sent();
        window
    }

    /// Progress of 7 on screen, and continuing it was confirmed.
    fn taking_over() -> Window {
        let mut window = Window::with_external();
        window.click("修复登录");
        window.message(progress(7, true, ProgressState::Live, &["做好了"]));
        window.sent();
        window.click("继续会话");
        window.click("结束那边并继续");
        window
    }
}

#[test]
fn a_host_without_the_capability_shows_nothing_new() {
    let mut window = Window::with_session();
    window.message(TermMessage::History(vec![history("claude-7", "以前的")]));
    let drawn = window.drawn();
    assert!(!drawn.contains("其他位置") && drawn.contains("以前的"), "{drawn}");
}

#[test]
fn sessions_elsewhere_are_listed_once() {
    let mut window = Window::with_external();
    window.message(TermMessage::History(vec![history("claude-7", "历史里的"), history("other", "以前的")]));
    let drawn = window.drawn();
    assert!(drawn.contains("其他位置运行中") && drawn.contains("终端 · 空闲 · ~/demo"), "{drawn}");
    assert!(drawn.contains("以前的") && !drawn.contains("历史里的"), "{drawn}");
    window.sent();
    window.message(TermMessage::ExternalSessions(Vec::new()));
    assert_eq!(window.sent(), [TermMessage::ListHistory], "the conversation that ended may be new there");
    let drawn = window.drawn();
    assert!(!drawn.contains("其他位置") && drawn.contains("历史里的"), "{drawn}");
}

#[test]
fn history_marks_what_runs_here() {
    let mut window = Window::with_external();
    window.message(TermMessage::History(vec![history("a", "正在做的")]));
    assert!(!window.drawn().contains("运行中 · "), "{}", window.drawn());
    let started = SessionInfo { claude_session_id: Some("a".into()), ..session(3, SessionState::Running) };
    window.sent();
    window.message(TermMessage::SessionChanged(started.clone()));
    window.message(TermMessage::SessionChanged(started));
    assert_eq!(window.sent(), [TermMessage::ListHistory], "started by another client");
    window.message(TermMessage::History(vec![HistoryItem { active_session: Some(3), ..history("a", "正在做的") }]));
    assert!(window.drawn().contains("运行中 · "), "{}", window.drawn());
    window.click("正在做的");
    assert_eq!(window.ui.shown.as_ref().unwrap().id, 3);
}

#[test]
fn progress_takes_the_place_of_the_terminal() {
    let mut window = Window::with_external();
    window.click("修复登录");
    assert_eq!(window.sent(), [TermMessage::Detach { id: 1 }, TermMessage::OpenProgress { process: process(7) }]);
    assert!(window.drawn().contains("正在读取进度"));
    window.message(progress(7, true, ProgressState::Live, &["第一段"]));
    window.message(progress(8, true, ProgressState::Live, &["别的会话"]));
    window.message(progress(7, false, ProgressState::Live, &["第二段"]));
    let drawn = window.drawn();
    for text in ["第一段", "第二段", "只读进度", "继续会话"] {
        assert!(drawn.contains(text), "no {text}: {drawn}");
    }
    assert!(!drawn.contains("别的会话") && !drawn.contains("Shift+Tab") && !drawn.contains("正在读取"), "{drawn}");
    window.frame(vec![Event::Text("ls".into())]);
    assert_eq!(window.sent(), []);

    window.ui.open(1);
    let (cols, rows) = window.ui.size;
    assert_eq!(window.sent(), [TermMessage::CloseProgress, TermMessage::Attach { id: 1, cols, rows }]);
    assert!(window.drawn().contains("Shift+Tab"));
}

#[test]
fn a_session_is_continued_after_confirming() {
    let mut window = Window::with_external();
    window.click("修复登录");
    window.sent();
    window.click("继续会话");
    let drawn = window.drawn();
    assert!(drawn.contains("会结束那里的 claude") && !drawn.contains("正在忙"), "{drawn}");
    let busy = ExternalSession { status: ExternalStatus::Busy, ..external(7, "修复登录") };
    window.message(TermMessage::ExternalSessions(vec![busy, external(8, "写文档")]));
    assert!(window.drawn().contains("它正在忙"), "the question follows the state");
    window.click("取消");
    assert_eq!(window.sent(), []);

    window.click("继续会话");
    window.click("结束那边并继续");
    let (cols, rows) = window.ui.size;
    let request = TermMessage::TakeOver { claude_session_id: "claude-7".into(), process: process(7), cols, rows };
    assert_eq!(window.sent(), [request]);
    assert!(window.drawn().contains("正在结束原来的 claude"));
    window.click("正在结束原来的 claude");
    window.ui.take_over(process(7));
    assert_eq!(window.sent(), []);

    // The process is gone before the session here is ready.
    window.message(progress(7, false, ProgressState::Ended, &[]));
    assert!(window.drawn().contains("正在结束原来的 claude"));
    window.sent();
    let created = SessionInfo { claude_session_id: Some("claude-7".into()), cols, rows, ..session(5, SessionState::Running) };
    window.message(TermMessage::Created(created));
    assert_eq!(window.sent(), [TermMessage::ListHistory, TermMessage::CloseProgress]);
    assert_eq!(window.ui.shown.as_ref().unwrap().id, 5);
    assert!(!window.drawn().contains("修复登录"), "the next list takes a moment");
}

#[test]
fn a_refusal_is_explained_and_can_be_tried_again() {
    let mut window = Window::taking_over();
    let failed = |id: &str| TermMessage::TakeOverFailed { claude_session_id: id.into(), message: "还没有退出".into() };
    window.message(failed("other"));
    assert!(window.ui.error.is_none());
    window.message(failed("claude-7"));
    window.sent();
    assert!(window.drawn().contains("还没有退出"));
    window.click("继续会话");
    window.click("结束那边并继续");
    assert!(matches!(window.sent()[..], [TermMessage::TakeOver { .. }]));
}

#[test]
fn another_session_created_meanwhile_is_not_the_answer() {
    let mut window = Window::taking_over();
    window.message(TermMessage::Created(session(4, SessionState::Running)));
    window.ui.watch(process(7));
    assert!(window.drawn().contains("正在结束原来的 claude"));
}

#[test]
fn a_user_who_went_elsewhere_stays_there() {
    let taken = SessionInfo { claude_session_id: Some("claude-7".into()), ..session(5, SessionState::Running) };
    for lost in [false, true] {
        let mut window = Window::taking_over();
        window.ui.open(1);
        window.sent();
        if lost {
            window.disconnect();
            window.connect_to_new_host();
            window.message(TermMessage::Sessions(vec![session(1, SessionState::Running), taken.clone()]));
        } else {
            window.message(TermMessage::Created(taken.clone()));
            assert_eq!(window.sent(), [TermMessage::ListHistory, TermMessage::Detach { id: 5 }]);
        }
        assert_eq!(window.ui.shown.as_ref().unwrap().id, 1);
        assert!(window.drawn().contains("已经在 sshr 里继续"));
    }
}

#[test]
fn a_user_who_creates_a_session_is_not_interrupted() {
    let taken = SessionInfo { claude_session_id: Some("claude-7".into()), ..session(5, SessionState::Running) };
    for lost in [false, true] {
        let mut window = Window::taking_over();
        window.ui.dialog = Some(Dialog::NewClaude(NewClaude::default()));
        if lost {
            window.disconnect();
            window.connect_to_new_host();
            window.message(TermMessage::Sessions(vec![taken.clone()]));
        } else {
            window.message(TermMessage::Created(taken.clone()));
        }
        assert!(window.ui.shown.is_none() && window.ui.dialog.is_some());
        assert!(window.ui.notice.as_ref().unwrap().contains("已经在 sshr 里继续"));
    }
}

#[test]
fn resuming_by_hand_ends_the_search_for_a_lost_answer() {
    let mut window = Window::taking_over();
    window.disconnect();
    window.connect_to_new_host();
    window.message(TermMessage::Sessions(Vec::new()));
    window.message(TermMessage::ExternalSessions(Vec::new()));
    window.ui.resume(&history("claude-7", "修复登录"));
    window.sent();
    let resumed = SessionInfo { claude_session_id: Some("claude-7".into()), ..session(5, SessionState::Running) };
    window.message(TermMessage::SessionChanged(resumed.clone()));
    assert_eq!(window.requests(), []);
    window.message(TermMessage::Created(resumed));
    assert!(window.ui.shown.as_ref().unwrap().id == 5 && window.ui.notice.is_none());
}

#[test]
fn an_answer_lost_with_the_connection_is_found_out_from_the_list() {
    let taken = SessionInfo { claude_session_id: Some("claude-7".into()), ..session(5, SessionState::Running) };
    // In the first list, or later while the host still waits for the process.
    for (list, change) in [(vec![taken.clone()], None), (vec![], Some(taken))] {
        let mut window = Window::taking_over();
        window.disconnect();
        window.connect_to_new_host();
        window.message(TermMessage::Sessions(list));
        if let Some(change) = change {
            assert!(window.ui.shown.is_none());
            let drawn = window.drawn();
            assert!(!drawn.contains("没有收到") && drawn.contains("还不知道结果"), "{drawn}");
            window.message(TermMessage::SessionChanged(change));
        }
        assert_eq!(window.ui.shown.as_ref().unwrap().id, 5);
        let attached = window.sent().iter().filter(|m| matches!(m, TermMessage::Attach { id: 5, .. })).count();
        assert_eq!(attached, 1);
        window.ui.give_up_continuing(Instant::now() + TAKE_OVER_WAIT);
        assert!(window.ui.error.is_none());
    }
}

#[test]
fn an_answer_that_stays_lost_is_reported_after_a_while() {
    let mut window = Window::taking_over();
    let later = |seconds| Instant::now() + Duration::from_secs(seconds);
    window.disconnect();
    window.ui.give_up_continuing(later(60));
    assert!(window.ui.error.is_none(), "the time counts from the new connection");
    window.connect_to_new_host();
    window.message(TermMessage::Sessions(vec![session(1, SessionState::Running)]));
    window.message(TermMessage::ExternalSessions(vec![external(7, "修复登录")]));
    window.ui.give_up_continuing(later(25));
    assert!(!window.drawn().contains("没有收到"));
    window.ui.give_up_continuing(later(31));
    let drawn = window.drawn();
    assert!(drawn.contains("没有收到继续的结果") && drawn.contains("点了会先让你确认"), "{drawn}");
}

#[test]
fn sessions_that_cannot_be_continued_say_why() {
    let mut window = Window::with_external();
    let app = ExternalSession { app: "t3-code".into(), take_over_blocked: Some("只能查看".into()), ..external(7, "一") };
    let shared = ExternalSession { active_session: Some(1), take_over_blocked: Some("也在会话 1".into()), ..external(8, "二") };
    window.message(TermMessage::ExternalSessions(vec![app, shared]));
    window.ui.watch(process(7));
    let drawn = window.drawn();
    assert!(drawn.contains("不能在这里继续：只能查看") && drawn.contains("“t3-code”") && !drawn.contains("继续会话"), "{drawn}");
    window.ui.watch(process(8));
    window.sent();
    window.click("打开 sshr 里的会话");
    assert_eq!(window.ui.shown.as_ref().unwrap().id, 1);
}

#[test]
fn a_session_running_elsewhere_is_not_resumed() {
    let mut window = Window::with_external();
    window.ui.dialog = Some(Dialog::ConfirmResume(history("claude-7", "修复登录")));
    let drawn = window.drawn();
    assert!(drawn.contains("请到那里继续"), "{drawn}");
    window.click("取消");
    window.ui.resume(&history("claude-7", "修复登录"));
    let sent = window.sent();
    assert!(sent.contains(&TermMessage::OpenProgress { process: process(7) }), "{sent:?}");
    assert!(!sent.iter().any(|m| matches!(m, TermMessage::Create { .. })), "{sent:?}");

    let finished = SessionInfo { claude_session_id: Some("claude-8".into()), ..session(2, SessionState::Exited { code: 0 }) };
    window.message(TermMessage::SessionChanged(finished));
    window.ui.restart(2);
    assert_eq!(window.sent(), [TermMessage::OpenProgress { process: process(8) }]);
}

#[test]
fn an_ended_process_keeps_its_progress() {
    let mut window = Window::with_external();
    window.ui.watch(process(7));
    window.message(progress(7, true, ProgressState::Live, &["做好了"]));
    window.sent();
    window.message(TermMessage::ExternalSessions(Vec::new()));
    window.message(progress(7, false, ProgressState::Ended, &["再见"]));
    assert_eq!(window.sent(), [TermMessage::ListHistory]);
    let drawn = window.drawn();
    assert!(drawn.contains("做好了") && drawn.contains("再见") && drawn.contains("已经结束"), "{drawn}");
    assert!(!drawn.contains("继续会话"), "{drawn}");
}

#[test]
fn the_page_survives_reconnecting_and_leaves_with_the_capability() {
    let mut window = Window::with_external();
    window.ui.watch(process(7));
    window.disconnect();
    window.sent();
    window.connect_to_new_host();
    // The connection asks again by itself, a new one does not.
    let opens = |window: &mut Window| window.sent().contains(&TermMessage::OpenProgress { process: process(7) });
    assert!(!opens(&mut window));
    window.ui.connect_by_hand();
    window.connect_to_new_host();
    assert!(opens(&mut window));
    window.connect_to("0.4.1");
    assert!(!window.drawn().contains("修复登录"));
}

#[test]
fn reading_earlier_progress_is_not_disturbed_by_more() {
    let mut window = Window::with_external();
    window.ui.watch(process(7));
    let texts: Vec<String> = (0..2000).map(|n| format!("第{n}条")).collect();
    window.message(progress(7, true, ProgressState::Live, &texts.iter().map(String::as_str).collect::<Vec<_>>()));
    window.frame(Vec::new());
    window.frame(Vec::new());
    assert!(window.drawn().contains("第1999条"), "starts at the end");
    window.message(progress(7, false, ProgressState::Live, &["新的"]));
    window.frame(Vec::new());
    assert!(window.drawn().contains("新的"), "follows at the end");

    let wheel = Event::MouseWheel {
        unit: egui::MouseWheelUnit::Point,
        delta: vec2(0.0, 2000.0),
        phase: egui::TouchPhase::Move,
        source: egui::MouseWheelSource::Unknown,
        modifiers: Modifiers::NONE,
    };
    window.frame(vec![Event::PointerMoved(pos2(700.0, 500.0)), wheel]);
    (0..60).for_each(|_| window.frame(Vec::new()));
    let places = |window: &mut Window| -> Vec<(String, Rect)> {
        window.draw(Vec::new()).into_iter().filter(|(text, _)| text.starts_with('第')).collect()
    };
    let before = places(&mut window);
    assert!(!before.is_empty() && !before.iter().any(|(text, _)| text == "第1999条"), "{before:?}");
    window.message(progress(7, false, ProgressState::Live, &["又一条", "再一条", "还有一条"]));
    window.frame(Vec::new());
    let after = places(&mut window);
    assert_eq!(before.len(), after.len());
    for ((old, old_place), (new, new_place)) in before.iter().zip(&after) {
        assert!(old == new && (old_place.min.y - new_place.min.y).abs() < 1.5, "{old} at {old_place:?}, {new} at {new_place:?}");
    }
}
