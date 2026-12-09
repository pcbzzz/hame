use hame_proto::control::session::{LiveKind, QuestionOption, SessionId};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use uuid::Uuid;

use super::*;
use crate::tui::render::Renderable;
use crate::tui::transcript::Transcript;

fn session(state: SessionState) -> SessionInfo {
    SessionInfo {
        id: SessionId::nil(),
        title: None,
        working_dir: "/w".into(),
        current_dir: "/w".into(),
        created_at: 0,
        archived: false,
        last_seq: 0,
        state,
        model: None,
        reasoning: None,
        mode: None,
    }
}

fn record(seq: Seq, event: SessionEvent) -> EventRecord {
    EventRecord {
        session: SessionId::nil(),
        seq,
        id: Uuid::now_v7(),
        ts: 0,
        event,
    }
}

fn event(model: &mut Model, seq: Seq, event: SessionEvent) {
    model.feed(FeedItem::Item(SubscriptionItem::Event {
        record: Box::new(record(seq, event)),
    }));
}

fn requested(id: PromptId, tool: &str) -> SessionEvent {
    SessionEvent::PermissionRequested {
        id,
        tool_use_id: "t".into(),
        tool: tool.into(),
        detail: "d".into(),
        reason: "r".into(),
        suggestions: Vec::new(),
    }
}

/// The transcript pane as text, one string per row.
fn transcript(model: &Model) -> Vec<String> {
    let transcript = Transcript::default();
    let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
    terminal
        .draw(|frame| {
            let area = frame.area();
            transcript.view(model).render(area, frame.buffer_mut());
        })
        .unwrap();
    let buffer = terminal.backend().buffer();

    (0..buffer.area.height)
        .map(|y| {
            (0..buffer.area.width)
                .map(|x| buffer[(x, y)].symbol())
                .collect()
        })
        .collect()
}

#[test]
fn a_question_prompt_keeps_its_last_question_until_the_reply_is_recorded() {
    let id = Uuid::now_v7();
    let question = |text: &str| Question {
        question: text.into(),
        header: "Pick".into(),
        options: vec![QuestionOption {
            label: "A".into(),
            description: String::new(),
            preview: None,
        }],
        multi_select: false,
    };
    let mut model = Model::open(session(SessionState::Running));
    event(
        &mut model,
        1,
        SessionEvent::QuestionAsked {
            id,
            tool_use_id: "t".into(),
            questions: vec![question("First?"), question("Second?")],
        },
    );

    let after_first = model.answer_question(id, "A".into());
    let after_last = model.answer_question(id, "B".into());

    assert_eq!(after_first, None);
    assert_eq!(after_last, Some(vec!["A".to_string(), "B".to_string()]));
    // The reply may not get through; the prompt can still be shown and answered again.
    let prompt = model.prompt.as_ref().unwrap();
    assert!(prompt.menu().height(60) > 0);
}

#[test]
fn an_open_prompt_older_than_the_first_page_is_found_by_paging_back() {
    let (answered, open) = (Uuid::now_v7(), Uuid::now_v7());
    let mut model = Model::open(session(SessionState::WaitingForApproval));
    model.feed(FeedItem::Item(SubscriptionItem::Head {
        from_seq: 5,
        gap: true,
    }));
    model.feed(FeedItem::Item(SubscriptionItem::CaughtUp { seq: 6 }));

    let before = model.wants_history(false);
    model.history(vec![
        record(4, requested(open, "Write")),
        record(
            3,
            SessionEvent::PermissionAnswered {
                id: answered,
                answer: Answer::Allow { remember: None },
            },
        ),
        record(2, requested(answered, "Bash")),
    ]);

    assert_eq!(before, Some(5));
    assert!(matches!(&model.prompt, Some(Prompt::Permission { id, .. }) if *id == open));
    assert_eq!(model.wants_history(false), None);
}

#[test]
fn a_prompt_answered_from_another_client_closes() {
    let id = Uuid::now_v7();
    let mut model = Model::open(session(SessionState::Running));
    event(&mut model, 1, requested(id, "Bash"));

    event(
        &mut model,
        2,
        SessionEvent::PermissionAnswered {
            id,
            answer: Answer::Allow { remember: None },
        },
    );

    assert_eq!(model.prompt, None);
}

#[test]
fn streamed_text_shows_once_after_its_block_is_stored() {
    let mut model = Model::open(session(SessionState::Running));
    model.feed(FeedItem::Item(SubscriptionItem::Snapshot {
        response: 3,
        blocks: vec![LiveBlock {
            index: 0,
            kind: LiveKind::Text,
            tool: None,
            text: "Hello there".into(),
            delta_seq: 4,
        }],
    }));

    event(
        &mut model,
        4,
        SessionEvent::BlockCompleted {
            index: 0,
            block: Block::text("Hello there"),
        },
    );

    let shown = transcript(&model)
        .iter()
        .filter(|row| row.contains("Hello there"))
        .count();
    assert_eq!(shown, 1);
}

fn tool_use(id: &str, name: &str, input: serde_json::Value) -> SessionEvent {
    SessionEvent::BlockCompleted {
        index: 0,
        block: Block::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
            complete: true,
            raw: None,
        },
    }
}

fn tool_result(id: &str, text: &str, is_error: bool) -> SessionEvent {
    SessionEvent::ToolResult {
        tool_use_id: id.into(),
        content: vec![Block::text(text)],
        is_error,
    }
}

#[test]
fn a_result_paged_in_before_its_call_still_shows_under_it() {
    let mut model = Model::open(session(SessionState::Idle));
    model.feed(FeedItem::Item(SubscriptionItem::Head {
        from_seq: 3,
        gap: true,
    }));

    // A history page comes newest first, so the result is seen before its call.
    model.history(vec![
        record(2, tool_result("t1", "hello\n", false)),
        record(
            1,
            tool_use("t1", "Bash", serde_json::json!({"command": "echo hello"})),
        ),
    ]);

    let rows = transcript(&model);
    let call = rows
        .iter()
        .position(|r| r.contains("Bash echo hello"))
        .unwrap();
    assert!(rows[call + 1].contains("hello"));
}

#[test]
fn reads_in_a_row_fold_into_one_line_but_a_failed_one_stays_visible() {
    let mut model = Model::open(session(SessionState::Idle));
    let read = |path: &str| serde_json::json!({"file_path": path});
    let calls = [
        ("a", "/a.rs", false),
        ("b", "/b.rs", false),
        ("c", "/c.rs", true),
    ];
    for (i, (id, path, failed)) in calls.into_iter().enumerate() {
        let seq = i as u64 * 2 + 1;
        event(&mut model, seq, tool_use(id, "Read", read(path)));
        event(&mut model, seq + 1, tool_result(id, "nope", failed));
    }

    let rows = transcript(&model);

    assert!(rows.iter().any(|r| r.contains("Read 2 files")));
    assert!(!rows.iter().any(|r| r.contains("/a.rs")));
    assert!(rows.iter().any(|r| r.contains("Read /c.rs")));
}

#[test]
fn streaming_text_shows_only_its_finished_lines() {
    let mut model = Model::open(session(SessionState::Running));
    model.feed(FeedItem::Item(SubscriptionItem::Snapshot {
        response: 1,
        blocks: vec![LiveBlock {
            index: 0,
            kind: LiveKind::Text,
            tool: None,
            text: "First line\nhalf a wo".into(),
            delta_seq: 2,
        }],
    }));

    let rows = transcript(&model);

    assert!(rows.iter().any(|r| r.contains("First line")));
    assert!(!rows.iter().any(|r| r.contains("half a wo")));
}
