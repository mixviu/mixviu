# The agent workflow

MixViu's maintainers use agents to build and test the project. A human sets
the direction and scope. A worker produces a change and the evidence for it.
Independent reviewers challenge that evidence, and a maintainer owns the
decision to land. Contributors can use the same pattern on a local clone.
The guide, brief template and lint are available in the Alpha. The rest of
the tooling is being packaged for after the Alpha.

## Plan in a private workspace

Keep a short `AGENTS.md` with the working rules and pointers to current
decisions. A contributor can use this layout in their own private workspace.

| Location | What belongs there |
| --- | --- |
| `_decisions/` | Agreed rules and design choices, with the reason and date |
| `_plan/` | Active plans and job briefs. Retire the plan when the work is done. |
| `_doc/` | Durable reference material and distilled evidence |
| `_journal/` | Daily actions, receipts, handovers and work still open |

Use `YYYY-MM-DD-lower-case-title.md` for dated decisions, plans and reference
notes, and `YYYY-MM-DD.md` for journals. Keep one `TODO-<component>.md` in
`_doc/` for each component with open gaps. When testing or review turns up a
gap, record where it was seen, the evidence, what needs to change and the
brief or PR that will address it. Brief the fix that day if the direction
is clear. When the fix ships, cite the PR when closing the entry.

Private notes can carry operational evidence. Before publishing a brief,
PR, log excerpt or example, remove real host names, network addresses,
credentials, operator paths and private workspace paths. Use
`example.org` or another `example.*` domain, RFC 5737 addresses such as
`192.0.2.10`, and `/home/user` for example home paths.

## Write and freeze the brief

Use the [brief template](templates/brief.md) to give a worker one bounded
job. Name the starting revision, the evidence, the intended result and the
scope. Give the job a single plain-text `Kind:` line with a lower-case kind.

| Kind | What the brief must say |
| --- | --- |
| `fix`, `feature`, `tooling`, `desk-bug` | `Verification:` names the exact command or gate that proves the work. `Stop when:` names the observable state that ends the job. |
| `review` | `Output:` names a report file in a review results directory or the reviewer's job directory. Reserve `last.md` for the worker's receipt. |
| Other kinds such as `research` or `docs` | State the question or deliverable and how the reader will know the job is done. The lint requires the kind for these briefs. |

A `desk-bug` brief keeps the feedback loop short. Read the affected desk's
state, make the smallest fix and run at most one existing proof under ten
minutes before hand-off. The `Finish` section calls for pushing the fix and
reporting the cause, breaking commit, new head and branch. Schedule the
remaining proofs and reviews as a second job after the desk ship. If a brief
requires suites or full proofs first, record the reason on an `Override:`
line. The lint reports the override on stderr.

Check a brief before starting the job.

```text
mix tools/brief_lint.mix brief.md
```

Freeze the brief once the job starts. If a new finding changes the work,
write a follow-up brief and start it when the current job ends. This keeps the
instructions the worker saw tied to the result it hands back.

## Run the job and hand it back

The worker uses an isolated branch and worktree, reads the repo's working
rules, makes the scoped change and runs the agreed verification. Record the
exact revision, what ran and what it showed, and any checks still owed.
Put the worker's receipt in its job directory. Use the receipt and the PR
body to give the next reader enough evidence to continue.

Keep any delegated check attached to the session that depends on it, so its
completion wakes the owner. Surface queueing as soon as it happens. On
MixViu's maintainer build service, a return code of 75 means the job did
not run. Requeue it and keep waiting for a result from a run that took place.
Outside contributors can follow the
[local build instructions](../CONTRIBUTING.md#mix-and-rust). Use the
fork-and-PR flow and put local build and smoke results in the PR.

## Review the change

The reviewer works read-only against the named revision and writes to the
brief's `Output:` path. They check whether the change meets the brief, what
could break and whether the evidence catches it. Findings name a location,
the consequence and whether it blocks landing. The worker fixes blocking
findings or records why they are closed. After the first full review, use
the follow-up diff for the next round.

Maintainers use two independent reviewer model families, both different
from the worker's family. Independent reads help catch assumptions one
family may share with the author. For Tier 2 changes, include an adversarial
review that challenges failure cases and trust assumptions. Sensitive paths
also require a security pass-or-fail verdict recorded against the reviewed
revision.
The code owner reads Tier 2 changes and owns the human approval. The
[review policy](../REVIEW.md) defines the tiers and review rules. Maintainers
arrange the required reviews for outside PRs.

## Land fast by day, strict once a night

MixViu's maintainers push branches for early hands-on testing on a desk
during the day. Daytime feedback can send a PR back for a fix. One strict
nightly batch checks the landing candidates and their required review and
security evidence, then runs the full gate on the resulting `main` before
shipping the build. This keeps the cost of the full checks out of each
daytime iteration.

Outside contributors can use the same short loop with a local smoke test
and a PR. [Contributing to MixViu](../CONTRIBUTING.md#how-a-change-lands)
describes the public submission and merge path.

## Keep the Bus boundary visible

When work reaches a live MixViu app or service, use the Bus as the one
boundary. Discover the app's actions and invoke them through the Bus so
operators and agents can observe what happened. Use the native facility and
extend its owning component when a capability is missing. Keep automation
in Mix and report a confirmed missing primitive with the evidence. See the
[architecture](architecture.md#what-mixviu-is) for the engine boundaries.

A refusal should help the person finish the job. Say what the tool cannot
handle and why, then give the best working alternative. For a CLI failure
or desktop notification, show the exact command with the person's actual
inputs where there is one. Include the same guidance in the `hint` field
of JSON or Bus replies. When a worker is blocked, the same principle applies
to its receipt. Name the blocker and the next action that can clear it.
