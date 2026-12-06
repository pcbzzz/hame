//! The task list: TaskCreate, TaskGet, TaskUpdate and TaskList, the agent's own plan for a
//! session (docs/architecture/tools.md#task-list). Tasks are session events, so every
//! client shows the same list.

use std::sync::Arc;

use futures_util::future::BoxFuture;
use hame_proto::control::session::{SessionEvent, SessionId, Task, TaskStatus};
use hame_proto::conversation::ToolDef;
use hame_store::Store;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{Access, Tool, ToolContext, ToolOutput, def, parse};

/// The task tools, all reading and writing the session's list in the store.
pub(crate) fn tools(store: &Arc<Store>) -> [Arc<dyn Tool>; 4] {
    [
        Arc::new(TaskCreate(Arc::clone(store))),
        Arc::new(TaskGet(Arc::clone(store))),
        Arc::new(TaskUpdate(Arc::clone(store))),
        Arc::new(TaskList(Arc::clone(store))),
    ]
}

/// The task tools touch nothing but the list, so they never ask and work in read-only mode.
const ACCESS: Access = Access::Other {
    needs_approval: false,
    read_only: true,
};

struct TaskCreate(Arc<Store>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateInput {
    subject: String,
    description: String,
    active_form: Option<String>,
}

impl Tool for TaskCreate {
    fn deferred(&self) -> bool {
        true
    }

    fn search_hint(&self) -> &'static str {
        "todo plan checklist steps"
    }

    fn when_to_use(&self) -> Option<&'static str> {
        Some("Track work of several steps as a task list the user sees")
    }

    fn def(&self) -> ToolDef {
        def(
            "TaskCreate",
            "Add a task to your task list for this session, which the user sees as you work. \
             Use the list for work of three or more steps, or when the user gives several \
             things to do; skip it for a single simple task or a conversation. Write the \
             subject as an imperative (\"Fix the login redirect\") and say in the description \
             what done looks like. New tasks start as pending: mark one in_progress with \
             TaskUpdate before you start it and completed as soon as it's done. Check \
             TaskList first so you don't add a task twice.",
            json!({
                "subject": {"type": "string", "description": "A short imperative title"},
                "description": {"type": "string", "description": "What needs doing"},
                "activeForm": {"type": "string", "description": "Shown while it's in progress, e.g. \"Running the tests\"; the subject if left out"},
            }),
            &["subject", "description"],
        )
    }

    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        ACCESS
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(async move {
            let input: CreateInput = match parse(input) {
                Ok(input) => input,
                Err(output) => return output,
            };

            change(&self.0, ctx.session, move |_, next_id| {
                let task = Task {
                    id: next_id,
                    subject: input.subject,
                    description: input.description,
                    active_form: input.active_form,
                    status: TaskStatus::Pending,
                    blocks: Vec::new(),
                    blocked_by: Vec::new(),
                };
                let text = format!("Task #{} created successfully: {}", task.id, task.subject);

                Ok((vec![SessionEvent::TaskChanged { task }], text))
            })
            .await
        })
    }
}

struct TaskGet(Arc<Store>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetInput {
    task_id: String,
}

impl Tool for TaskGet {
    fn deferred(&self) -> bool {
        true
    }

    fn search_hint(&self) -> &'static str {
        "todo plan details"
    }

    fn def(&self) -> ToolDef {
        def(
            "TaskGet",
            "Show one task from your task list in full: its description, status and what it \
             blocks or waits for.",
            json!({
                "taskId": {"type": "string", "description": "The task's id"},
            }),
            &["taskId"],
        )
    }

    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        ACCESS
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(async move {
            let input: GetInput = match parse(input) {
                Ok(input) => input,
                Err(output) => return output,
            };
            let session = ctx.session;

            let task = self
                .0
                .read(move |tx| tx.tasks().get(session, &input.task_id))
                .await;

            match task {
                Ok(Some(task)) => ToolOutput::text(details(&task)),
                Ok(None) => ToolOutput::error("Task not found"),
                Err(e) => ToolOutput::error(format!("Couldn't read the task list: {e}")),
            }
        })
    }
}

struct TaskUpdate(Arc<Store>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInput {
    task_id: String,
    subject: Option<String>,
    description: Option<String>,
    active_form: Option<String>,
    status: Option<NewStatus>,
    #[serde(default)]
    add_blocks: Vec<String>,
    #[serde(default)]
    add_blocked_by: Vec<String>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum NewStatus {
    Pending,
    InProgress,
    Completed,
    Deleted,
}

impl Tool for TaskUpdate {
    fn deferred(&self) -> bool {
        true
    }

    fn search_hint(&self) -> &'static str {
        "todo plan status done progress"
    }

    fn def(&self) -> ToolDef {
        def(
            "TaskUpdate",
            "Change a task in your task list. Mark it in_progress when you start it and \
             completed only when it's fully done (not with failing tests or work left); \
             deleted takes it off the list. addBlocks and addBlockedBy record that one task \
             has to wait for another.",
            json!({
                "taskId": {"type": "string", "description": "The task's id"},
                "subject": {"type": "string", "description": "A new title"},
                "description": {"type": "string", "description": "A new description"},
                "activeForm": {"type": "string", "description": "Shown while it's in progress, e.g. \"Running the tests\""},
                "status": {"type": "string", "enum": ["pending", "in_progress", "completed", "deleted"], "description": "Its new status"},
                "addBlocks": {"type": "array", "items": {"type": "string"}, "description": "Tasks that can't start until this one is done"},
                "addBlockedBy": {"type": "array", "items": {"type": "string"}, "description": "Tasks this one waits for"},
            }),
            &["taskId"],
        )
    }

    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        ACCESS
    }

    fn run(&self, input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(async move {
            let input: UpdateInput = match parse(input) {
                Ok(input) => input,
                Err(output) => return output,
            };

            change(&self.0, ctx.session, move |list, _| list.update(input)).await
        })
    }
}

struct TaskList(Arc<Store>);

impl Tool for TaskList {
    fn deferred(&self) -> bool {
        true
    }

    fn search_hint(&self) -> &'static str {
        "todo plan next"
    }

    fn def(&self) -> ToolDef {
        def(
            "TaskList",
            "List every task in your task list with its status and the open tasks it waits \
             for. After finishing a task, check here for what's next: lowest id first among \
             pending tasks that wait for nothing.",
            json!({}),
            &[],
        )
    }

    fn access(&self, _input: &Value, _ctx: &ToolContext) -> Access {
        ACCESS
    }

    fn run(&self, _input: Value, ctx: ToolContext) -> BoxFuture<'_, ToolOutput> {
        Box::pin(async move {
            let session = ctx.session;

            match self.0.read(move |tx| tx.tasks().list(session)).await {
                Ok(tasks) => ToolOutput::text(List(tasks).summary()),
                Err(e) => ToolOutput::error(format!("Couldn't read the task list: {e}")),
            }
        })
    }
}

/// Changes the session's list in one transaction, so parallel calls see each other's
/// changes: `f` gets the list as it stands and the next new task's id, and returns the
/// events to record and the result's text, or an error message.
async fn change(
    store: &Arc<Store>,
    session: SessionId,
    f: impl FnOnce(List, String) -> Result<(Vec<SessionEvent>, String), String> + Send + 'static,
) -> ToolOutput {
    let changed = store
        .write(move |tx| {
            let list = List(tx.tasks().list(session)?);
            let next_id = tx.tasks().next_id(session)?;
            let changed = f(list, next_id);
            if let Ok((events, _)) = &changed {
                for event in events {
                    tx.sessions().append(session, event.clone())?;
                }
            }

            Ok(changed)
        })
        .await;

    match changed {
        Ok(Ok((_, text))) => ToolOutput::text(text),
        Ok(Err(message)) => ToolOutput::error(message),
        Err(e) => ToolOutput::error(format!("Couldn't change the task list: {e}")),
    }
}

/// A session's tasks as they stand, in order of creation.
struct List(Vec<Task>);

impl List {
    fn get(&self, id: &str) -> Option<&Task> {
        self.0.iter().find(|task| task.id == id)
    }

    /// The events an update records, and its result's text.
    fn update(self, input: UpdateInput) -> Result<(Vec<SessionEvent>, String), String> {
        let Some(task) = self.get(&input.task_id) else {
            return Err("Task not found".into());
        };
        if input.status == Some(NewStatus::Deleted) {
            return Ok(self.delete(&input.task_id));
        }
        for other in input.add_blocks.iter().chain(&input.add_blocked_by) {
            if *other == task.id {
                return Err(format!("Task #{other} can't wait for itself."));
            }
            if self.get(other).is_none() {
                return Err(format!("Task #{other} not found"));
            }
        }

        let mut task = task.clone();
        let mut others: Vec<Task> = Vec::new();
        let mut fields = Vec::new();
        if let Some(subject) = input.subject.filter(|s| *s != task.subject) {
            task.subject = subject;
            fields.push("subject");
        }
        if let Some(description) = input.description.filter(|d| *d != task.description) {
            task.description = description;
            fields.push("description");
        }
        if let Some(form) = input
            .active_form
            .filter(|f| task.active_form.as_ref() != Some(f))
        {
            task.active_form = Some(form);
            fields.push("activeForm");
        }
        let status = input.status.map(|status| match status {
            NewStatus::Pending => TaskStatus::Pending,
            NewStatus::InProgress => TaskStatus::InProgress,
            NewStatus::Completed | NewStatus::Deleted => TaskStatus::Completed,
        });
        if let Some(status) = status.filter(|s| *s != task.status) {
            task.status = status;
            fields.push("status");
        }
        let mut link = |other: &str, blocks: bool| {
            let entry = match others.iter().position(|t| t.id == other) {
                Some(i) => i,
                None => {
                    others.push(self.get(other).expect("checked above").clone());
                    others.len() - 1
                }
            };
            let (theirs, ours) = match blocks {
                true => (&mut others[entry].blocked_by, &mut task.blocks),
                false => (&mut others[entry].blocks, &mut task.blocked_by),
            };
            let added = !ours.iter().any(|id| id == other);
            if added {
                ours.push(other.to_string());
                theirs.push(task.id.clone());
            }
            added
        };
        if input
            .add_blocks
            .iter()
            .fold(false, |any, other| link(other, true) | any)
        {
            fields.push("blocks");
        }
        if input
            .add_blocked_by
            .iter()
            .fold(false, |any, other| link(other, false) | any)
        {
            fields.push("blockedBy");
        }

        if fields.is_empty() {
            return Ok((Vec::new(), format!("Task #{} already says that", task.id)));
        }
        let text = format!("Updated task #{} {}", task.id, fields.join(", "));
        let events = std::iter::once(task)
            .chain(others)
            .map(|task| SessionEvent::TaskChanged { task })
            .collect();

        Ok((events, text))
    }

    /// Takes a task off the list, and out of every other task's links.
    fn delete(self, id: &str) -> (Vec<SessionEvent>, String) {
        let mut events = vec![SessionEvent::TaskDeleted { id: id.to_string() }];
        for mut task in self.0 {
            let before = task.blocks.len() + task.blocked_by.len();
            task.blocks.retain(|other| other != id);
            task.blocked_by.retain(|other| other != id);
            if task.id != id && task.blocks.len() + task.blocked_by.len() != before {
                events.push(SessionEvent::TaskChanged { task });
            }
        }

        (events, format!("Updated task #{id} deleted"))
    }

    /// One line per task, with the open tasks it still waits for.
    fn summary(&self) -> String {
        if self.0.is_empty() {
            return "No tasks found".into();
        }

        self.0
            .iter()
            .map(|task| {
                let waiting: Vec<String> = task
                    .blocked_by
                    .iter()
                    .filter(|id| {
                        self.get(id)
                            .is_some_and(|t| t.status != TaskStatus::Completed)
                    })
                    .map(|id| format!("#{id}"))
                    .collect();
                let mut line = format!("#{} [{}] {}", task.id, status(task.status), task.subject);
                if !waiting.is_empty() {
                    line.push_str(&format!(" [blocked by {}]", waiting.join(", ")));
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A task in full, for TaskGet.
fn details(task: &Task) -> String {
    let ids = |ids: &[String]| {
        ids.iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut text = format!(
        "Task #{}: {}\nStatus: {}\nDescription: {}",
        task.id,
        task.subject,
        status(task.status),
        task.description
    );
    if !task.blocked_by.is_empty() {
        text.push_str(&format!("\nBlocked by: {}", ids(&task.blocked_by)));
    }
    if !task.blocks.is_empty() {
        text.push_str(&format!("\nBlocks: {}", ids(&task.blocks)));
    }

    text
}

fn status(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "pending",
        TaskStatus::InProgress => "in_progress",
        TaskStatus::Completed => "completed",
    }
}

#[cfg(test)]
mod tests {
    use tokio::sync::watch;

    use super::*;

    struct Fixture {
        _dir: tempfile::TempDir,
        tools: [Arc<dyn Tool>; 4],
        ctx: ToolContext,
    }

    async fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("hame.db")).unwrap();
        let working_dir = dir.path().display().to_string();
        let session = store
            .write(move |w| w.sessions().create(None, working_dir))
            .await
            .unwrap()
            .session
            .id;
        let ctx = ToolContext {
            session,
            call: "c".into(),
            working_dir: dir.path().to_path_buf(),
            pause: watch::channel(false).1,
        };

        Fixture {
            _dir: dir,
            tools: tools(&store),
            ctx,
        }
    }

    impl Fixture {
        async fn call(&self, tool: &str, input: Value) -> String {
            let tool = self.tools.iter().find(|t| t.def().name == tool).unwrap();
            let output = tool.run(input, self.ctx.clone()).await;
            assert!(!output.is_error, "{output:?}");

            match &output.content[..] {
                [hame_proto::conversation::Block::Text { text, .. }] => text.clone(),
                other => panic!("not one text block: {other:?}"),
            }
        }

        async fn create(&self, subject: &str) -> String {
            self.call(
                "TaskCreate",
                json!({"subject": subject, "description": "d"}),
            )
            .await
        }
    }

    #[tokio::test]
    async fn tasks_created_in_parallel_never_share_an_id() {
        let f = fixture().await;

        let (a, b) = tokio::join!(f.create("a"), f.create("b"));

        let mut created = [a, b];
        created.sort();
        assert_eq!(
            created,
            [
                "Task #1 created successfully: a",
                "Task #2 created successfully: b"
            ]
        );
    }

    #[tokio::test]
    async fn a_deleted_tasks_id_is_never_reused_and_its_links_go_with_it() {
        let f = fixture().await;
        f.create("build").await;
        f.create("test").await;
        f.call("TaskUpdate", json!({"taskId": "2", "addBlockedBy": ["1"]}))
            .await;
        assert_eq!(
            f.call("TaskList", json!({})).await,
            "#1 [pending] build\n#2 [pending] test [blocked by #1]"
        );

        f.call("TaskUpdate", json!({"taskId": "1", "status": "deleted"}))
            .await;

        assert_eq!(f.create("ship").await, "Task #3 created successfully: ship");
        assert_eq!(
            f.call("TaskGet", json!({"taskId": "2"})).await,
            "Task #2: test\nStatus: pending\nDescription: d"
        );
    }

    #[tokio::test]
    async fn a_completed_task_no_longer_blocks_the_ones_waiting_for_it() {
        let f = fixture().await;
        f.create("build").await;
        f.create("test").await;
        f.call("TaskUpdate", json!({"taskId": "1", "addBlocks": ["2"]}))
            .await;

        f.call("TaskUpdate", json!({"taskId": "1", "status": "completed"}))
            .await;

        assert_eq!(
            f.call("TaskList", json!({})).await,
            "#1 [completed] build\n#2 [pending] test"
        );
    }
}
