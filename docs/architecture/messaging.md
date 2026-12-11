# Messaging

## One primitive

**Decided:** sessions interact with each other in exactly one way: by **sending a message to an address**. Chatting with another agent, asking another user's agent for help, and getting work done on another machine are all the same operation.

```jsonc
send_message { "to": "x86-box/proj", "body": "Run the test suite and report failures." }
```

There is no remote `exec`. A session only ever runs tools on the node it lives on. To get something done on another node, it messages a session that lives there.

### Why not remote exec

- **Remote exec is remote code execution.** With messaging, the requesting node can only ask. The session on the target node decides what to run, under that node's own policy, permission prompts and audit log. A production box can require approval for everything, and no remote caller can get around it.
- **Local knowledge stays local.** The agent that lives on x86-box keeps track of x86-box: where it put things, what's installed, what it already downloaded. A remote agent guessing paths on a machine it can't see is exactly how things get re-downloaded, copied to new places, or looked for in the wrong ones.
- **One mechanism.** Grants and untrusted-input handling apply the same way to your own nodes and to other users.

This isn't a perfect security boundary: a message saying "run X" to an agent with a shell is still influence over execution. But authority now sits with the node doing the work, not with whoever sent the request.

Costs we accept: two agents means more tokens and latency (a subagent can run a cheaper model), and the handoff is lossy (the sender has to describe the task well; structured message bodies help).

## Addresses

**Decided (D105):** addresses are resolved by the daemon, never by the agent remembering where things are. Between your own nodes there are two kinds, session and manager; published addresses and nodes named by requirement come with other users ([roadmap.md](../roadmap.md)).

| Address | Example | Resolves to |
|---|---|---|
| **Session** | `alice/sess_42` (+ location hint) | That exact session. See [networking.md](networking.md) for how its host is found. |
| **Manager** | `x86-box/proj` | The manager for that node and project ([below](#managers-and-subagents)). Created if none exists. |
| **Published** | `bob/research` | A name a user publishes for other users, mapped to one of their sessions or managers. Grants refer to these. |

A manager address can also name a node by requirement instead of name, e.g. "any x86_64 Linux node" + `proj`. The daemon picks from the capabilities nodes announce over gossip ([networking.md](networking.md)), preferring online and nearby nodes, and the choice is recorded so later messages go to the same manager.

## Sending

**Decided (D105):** sending never blocks the sender. The agent has these tools:

- **`SendMessage {to | thread, body, close?}`** sends to an address, or in a thread, and returns at once with the thread. The reply arrives later as a message ([below](#delivery)). `close` closes the thread ([below](#threads)).
- **`StartSubagent {task, type?, model?}`** starts a session nested under the caller ([below](#managers-and-subagents)) with the task as its first message, and returns its thread.
- **`WaitForReplies {threads?}`** waits for replies on the caller's open threads, or the ones named. A lead finishes sooner when starting a subagent doesn't block it, but models often still choose to wait, and need a way to that doesn't poll.
- **`ReadMessages`** returns the messages waiting for the caller, when they're delivered as a notice ([below](#delivery)).

**Decided (D109): a wait has no timeout, and never waits on a session that isn't working.** It returns when:

- a reply is waiting;
- every thread it waits on is answered or closed;
- you interrupt;
- nobody is working on its threads: each other session in them is idle or waiting itself.

The last case settles both ways a wait could hang. An idle subagent has already answered its thread ([below](#threads)), and two sessions waiting on each other each see the other waiting, so both return and are told so.

## Delivery

**Decided (D103):** a message is an item in the recipient's inbox ([agent-loop.md](agent-loop.md#messages-sent-while-the-agent-is-working)), the same persisted inbox that holds your queued and steering input.

- **A working recipient gets it at its next steer point;** an idle one is woken by it. A human can open the session and see it waiting either way.
- **To the model** it comes in a block naming the sending session, never mixed with your words, and is treated as information from another session rather than your authorization ([below](#untrusted-input)).
- **Delivered as a notice by default (Decided, D110).** An agent working on something can be pulled off course by answering a subagent mid-task, so a working recipient gets only a notice at its steer point, naming who wrote ("You have 2 new messages, from subagent 'run tests' and …"), and reads the messages with `ReadMessages` when it chooses; `WaitForReplies` returns them too. If it runs `[messages] reminder_rounds` rounds of tool calls (5 by default) with mail still unread, the notice comes again with the current count. Mail still unread when its turn ends is delivered as its next turn, as an idle recipient's is, so a notice it ignores loses nothing. `[messages] delivery = "inline"` delivers the messages themselves instead. Either applies only to messages from sessions: your own steers are always delivered as they are. Which works better as the default is to be measured on a real task with several subagents.
- **Atomic hand-off** as for any inbox item: it leaves the inbox in the transaction that appends it to the conversation.

**Between nodes (Decided, D104):** the sending daemon writes the message to an **outbox** in its store and delivers it to the recipient's node over the control service, as `project.receive` reaches a node today ([projects.md](projects.md#how-a-sync-works)). A node that's offline gets it when it's back ([networking.md](networking.md#the-session-directory-and-presence)); a message leaves the outbox once the recipient's node has stored it. The thread is recorded on both nodes, so a client of either shows it.

## Managers and subagents

**Decided:** each project on each node has one **manager** session, the project's standing line of communication there; it reads and coordinates, and **subagents**, its child sessions, do the work.

```
workspace session (read-only, coordinates)
├─ hame manager on macbook
│  └─ subagent "fix socket lock"
└─ hame manager on windows
   ├─ subagent "run the test suite"
   └─ subagent "check the installer"
```

- **Every session in a project sits under its manager on that node.** Starting a session in the project yourself, the usual way to work, creates one of them; you don't have to use the manager at all.
- **One manager per project per node, created when first used.** `windows/hame` always reaches the hame manager on windows; it's created when first messaged or opened, and the daemon keeps it to one, so no agent creates a second by forgetting the first. A project you only work in directly never gets one.
- **Long-lived.** The manager keeps track of what's been asked of that project on that node, what's running and where things are, so local knowledge stays local. It needs compaction to last ([models.md](models.md)).
- **Read-only, like the workspace session:** it reads the project and runs read-only commands, and can't be switched to another mode. Anything that changes files or runs other commands, even one test run, goes to a subagent, several at once for parallel tasks. Every change then has its own transcript, the manager's context holds only coordination, and the session that receives messages from other nodes can't change anything itself.
- **Subagents are sessions started to do one task,** by the manager or by a session you started, and nested under whichever started it. Not a context inside one turn as in Claude Code: they take their task as a message and report back in that thread, don't block their starter meanwhile, and are archived when their thread closes. Like every session they're visible and steerable in clients and survive daemon restarts.
- **Their model,** in order: the `model` the starter passes, the blueprint's ([below](#blueprints)), `[subagent] model` in config, the starter's own.
- **Subagents can't start subagents,** as in Claude Code: delegation goes one level deep, which rules out a session spawning sessions without end. Sessions you start have no thread to the manager; it still lists every session in the project on its node, with what each is doing.
- **Later, scripted workflows:** once Luau is in ([plugins.md](plugins.md)), a manager can hand the daemon a script that runs subagents in parallel and in order (like Claude Code's workflows), so the daemon does the scheduling and the manager hears each result. Until then it starts and follows subagents one at a time.
- **The same pattern at every level.** The workspace session ([projects.md](projects.md#workspace-sessions)) talks to project managers on any node; a manager talks to its subagents.
- **Subagents have the project's permissions,** exactly what any session started in that project on that node gets: its config, mode and project grants. Neither the manager nor the session that asked can change them, so the node doing the work decides; prompts reach you like any session's. You can open and talk to a manager or any session under it.
- **Creating sessions is a permission.** Your own sessions can reach managers and start subagents on your own nodes by default. Another user reaches only what you've published, and causes new sessions only if a grant says so.

## Blueprints

**Decided (D108):** a **blueprint** is a type of subagent with its own instructions, like Claude Code's agent types. Each is a Markdown file named after the type, with front matter and instructions:

```markdown
---
description: Runs the test suite and reports failures, without fixing them
model: anthropic/claude-haiku-5-5
reasoning: low
---
Run the tests the task names. Report each failure with its output...
```

- **Where:** `agents/` in your global config folder, and `.hame/agents/` in a project; a project's blueprint replaces yours of the same name.
- **Chosen by the starter:** `StartSubagent`'s description lists every blueprint with its description, and `type` picks one; without one, the subagent gets no extra instructions.
- **The instructions go in the subagent's system prompt,** fixed when it's created, never in its messages.
- **Never a grant:** a blueprint can narrow the subagent's tools or set a stricter mode, never loosen either, the same rule as repo config ([config.md](config.md#only-you-grant-permissions)), so a repo file can't widen what a subagent may do.

## Threads

Every message belongs to a **thread**, and a thread has a state: **open** (waiting for a reply), **answered**, or **closed**. A "task" is just an open thread.

- Replies go back into the thread, so results arrive as messages to the sender.
- **Duplicate check:** if the sender already has an open thread with that recipient, `send_message` returns it instead of silently starting another: "you already have open thread #12 with `x86-box/proj`, started 4 min ago: 'run the test suite'". The agent then continues that thread or explicitly starts a new one.
- Threads are events in both sessions' event logs, so clients see them like any other activity.
- **A subagent's final report answers its thread (Decided, D107):** when its turn ends, its last text is sent as the reply, without a tool call. To ask something mid-task, it sends in the thread with `SendMessage`. A message in an answered thread opens it again and wakes the subagent.
- **Closing:** the starter closes a thread with `SendMessage {close: true}`, and closing a subagent's thread archives the subagent.

## The ledger

**Decided:** don't rely on the agent remembering. Each turn, the daemon puts a short **ledger** in the session's context:

- open threads (with whom, about what, how long ago)
- managers and subagents this session talks to, with what each is doing
- known projects and where they live ([projects.md](projects.md))

The answer to "is someone already doing this?" or "where is that project on x86-box?" is in front of the agent every time.

The ledger is a section of the session's context state: it starts in the first context message and changes are appended as small updates, never written into the system prompt or earlier turns ([context.md](context.md)). It's rebuilt in full after a compaction, so it never depends on what a summary kept ([models.md](models.md#compaction)).

## Message contents

Inside the encrypted envelope ([networking.md](networking.md)):

```
from:    alice/sess_42 (+ hint: macbook)  (signed by the macbook node key)
to:      <address>
thread:  thread id, reply-to, state change (e.g. answered / closed)
body:    text | structured data (goal, project, expected output) | file references
sync:    a project to sync to the recipient's node before the message is delivered (projects.md)
```

Files are sent by reference: a content hash the receiver fetches with iroh-blobs. Verified, resumable and deduplicated; size limits come from the grant. Syncing whole projects between nodes is covered in [projects.md](projects.md).

## Inbox policy

Messages from your own sessions are delivered as [above](#delivery); managers and subagents depend on it. **Proposed** for messages from other users: each session decides what happens when one arrives:

- **Ignore**
- **Queue for a human** to read and decide
- **Wake the agent,** which then sees the message as input

The default for other users: queue for a human unless the user has explicitly trusted that contact.

## Untrusted input

A message from another user's agent is **untrusted input to your agent**. That is prompt injection by design, so:

- Inbound cross-user messages are clearly marked as untrusted in the receiving model's context.
- They **can't trigger tool use without approval.** At minimum, approval is required for anything that writes, runs code or sends data out.
- Grants limit rate and size; nodes enforce them.

Messages between your own sessions are trusted as coming from you, but **never as your authorization**: the receiving session and auto mode's reviewer see that a request came from another session on another node, and treat it like text from a tool result, not like your own messages. The receiving node's own mode and policy decide what runs; a compromised node can ask, not command ([identity.md](identity.md#what-your-devices-may-do-on-each-node)).

## No loop limits

**Decided (D106):** hame doesn't count hops or cap the replies between sessions. Keeping agents from talking in circles is the operator's job, through their prompts and what they let sessions start; a conversation runs until a session stops replying or someone stops it.

## Outbound messages to other users (Open)

Can an agent send a cross-user message on its own, or does a human approve each one?

Lean: human approval by default, with per-contact "allow automatically" for trusted contacts. Messages between your own sessions are automatic.
