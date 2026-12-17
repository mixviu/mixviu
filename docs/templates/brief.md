# Agent brief template

Copy one of the blocks below into a new file and replace the placeholders.
Set `Kind:` once. Keep each contract field on its own line. Run
`mix tools/brief_lint.mix brief.md` on your copy before starting the job,
then freeze the brief. Don't lint this template itself: it holds two
briefs, so the lint refuses it as a whole. See
[the agent workflow](../agent-workflow.md).

## General brief

Use `fix`, `feature` or `tooling` for a change. For a read-only review,
use `Kind: review` and give a dedicated path such as
`Output: reports/pr-1-review.md`. Use the scope to name the revision and
review questions. Leave `last.md` for the worker's receipt.

```markdown
Kind: feature
Verification: <exact command or gate, and what it must show>
Stop when: <observable completion state, including the hand-off>

# <Short title>

## Outcome

<What should change and who needs it?>

## Evidence

<Starting branch and revision, relevant links, and what was observed.>

## Scope

<Deliverables, constraints and decisions already made.>

## Finish

<Where to report the result, which evidence to include and who needs it.>
```

## Desk bug

If a pre-ship suite or full proof is essential, add one `Override:` line
with the reason. The lint reports that reason on stderr.

```markdown
Kind: desk-bug
Verification: <the exact command for one existing proof under ten minutes>
Stop when: the fix is pushed and the cause, breaking commit, new head and branch are reported

# <Short title>

## Evidence

<Affected desk, installed revision, observed state and expected behaviour.>

## Scope

Read the desk state before running a headless proof. Make the smallest fix.
Use a second job for the remaining proofs and reviews after the desk ship.

## Finish

Push the fix. Report the cause, breaking commit, new head and branch. Stop.
```
