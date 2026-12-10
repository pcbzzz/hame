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
- **One mechanism.** Grants, untrusted-input handling and loop budgets apply the same way to your own nodes and to other users.

This isn't a perfect security boundary: a message saying "run X" to an agent with a shell is still influence over execution. But authority now sits with the node doing the work, not with whoever sent the request.

Costs we accept: two agents means more tokens and latency (a worker can run a cheaper model), and the handoff is lossy (the sender has to describe the task well; structured message bodies help).

## Addresses

**Proposed:** three kinds of address, all resolved by the daemon, never by the agent remembering where things are.

| Address | Example | Resolves to |
|---|---|---|
| **Session** | `alice/sess_42` (+ location hint) | That exact session. See [networking.md](networking.md) for how its host is found. |
| **Worker** | `x86-box/proj` | The worker for that node and project. Created if none exists. |
| **Published** | `bob/research` | A name a user publishes for other users, mapped to one of their sessions or workers. Grants refer to these. |

A worker address can also name a node by requirement instead of name, e.g. "any x86_64 Linux node" + `proj`. The daemon picks from the capabilities nodes announce over gossip ([networking.md](networking.md)), preferring online and nearby nodes, and the choice is recorded so later messages go to the same worker.

## Workers

**Open (the whole section):** the design below is a first sketch and needs revisiting before phase 2. One worker session per node and project probably won't work well in practice, e.g. for parallel tasks, or unrelated tasks piling into one context. What should stay is the goal: the daemon, not the agent, keeps track of which sessions exist and what they're doing.

The first sketch: a **worker** is an ordinary session the daemon finds by **(node, project)**.

- **Get-or-create, never spawn.** Sending to `x86-box/proj` reaches the existing worker if there is one, and creates it otherwise. Because the daemon removes duplicates, an agent can't create a second worker by forgetting the first.
- **Parallel workers are explicit.** Sending with `new: true` creates an additional worker. A duplicate is never an accident.
- **Long-lived.** A worker keeps its history, so it remembers what it did on that node last time.
- **Creating workers is a permission.** Your own sessions can create workers on your own nodes by default. Another user can only reach workers you've published, and can only cause new ones to be created if a grant says so.

A workspace session ([projects.md](projects.md#workspace-sessions)) is one answer to the goal: one read-only session that knows the projects and their sessions and coordinates them by message.

Open: worker lifecycle (when idle workers are archived), which model and tools a worker gets by default, and whether a worker's context starts empty or with a briefing from its creator.

## Threads

Every message belongs to a **thread**, and a thread has a state: **open** (waiting for a reply), **answered**, or **closed**. A "task" is just an open thread.

- Replies go back into the thread, so results arrive as messages to the sender.
- **Duplicate check:** if the sender already has an open thread with that recipient, `send_message` returns it instead of silently starting another: "you already have open thread #12 with `x86-box/proj`, started 4 min ago: 'run the test suite'". The agent then continues that thread or explicitly starts a new one.
- Threads are events in both sessions' event logs, so clients see them like any other activity.

## The ledger

**Proposed:** don't rely on the agent remembering. Each turn, the daemon puts a short **ledger** in the session's context:

- open threads (with whom, about what, how long ago)
- workers this session has used
- known projects and where they live ([projects.md](projects.md))

The answer to "is someone already doing this?" or "where is that project on x86-box?" is in front of the agent every time.

The ledger is a section of the session's context state: it starts in the first context message and changes are appended as small updates, never written into the system prompt or earlier turns ([context.md](context.md)).

## Message contents

Inside the encrypted envelope ([networking.md](networking.md)):

```
from:    alice/sess_42 (+ hint: macbook)  (signed by the macbook node key)
to:      <address>
thread:  thread id, reply-to, state change (e.g. answered / closed)
body:    text | structured data (goal, project, expected output) | file references
sync:    a project to sync to the recipient's node before the message is delivered (projects.md)
budget:  hop count, remaining token/cost budget for this conversation
```

Files are sent by reference: a content hash the receiver fetches with iroh-blobs. Verified, resumable and deduplicated; size limits come from the grant. Syncing whole projects between nodes is covered in [projects.md](projects.md).

## Inbox policy (Proposed)

Each session decides what happens when a message arrives:

- **Ignore**
- **Queue for a human** to read and decide
- **Wake the agent,** which then sees the message as input

Defaults differ by source: messages from your own sessions wake the agent (workers depend on this); messages from other users queue for a human unless the user has explicitly trusted that contact.

## Untrusted input

A message from another user's agent is **untrusted input to your agent**. That is prompt injection by design, so:

- Inbound cross-user messages are clearly marked as untrusted in the receiving model's context.
- They **can't trigger tool use without approval.** At minimum, approval is required for anything that writes, runs code or sends data out.
- Grants limit rate and size; nodes enforce them.

Messages between your own sessions are trusted at the level of the sending device's scopes, but the receiving node's own policy still decides what its sessions may run without approval.

## Loop protection

Two agents replying to each other forever is the first bug this system will hit, even between your own sessions.

- Every conversation carries a **hop count** and a **token/cost budget**, decremented by each reply.
- When either runs out, the conversation stops and a human is notified.
- Per-session and per-contact rate limits as a backstop.

## Outbound messages to other users (Open)

Can an agent send a cross-user message on its own, or does a human approve each one?

Lean: human approval by default, with per-contact "allow automatically" for trusted contacts. Messages between your own sessions are automatic.
