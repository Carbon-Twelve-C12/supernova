---- MODULE MostWorkReorg ----
\* Formal specification of the live fork choice: the valid chain with the most work wins, however
\* far back it splits off, and a reorganization survives crashes, write errors and invalid blocks.
\*
\* Rust source: node/src/storage/persistence.rs
\*   - ChainState::process()               -> ReceiveBlock, Reoffer
\*   - ChainState::reorganize_to()         -> Retarget     (the best valid chain after a bad block)
\*   - ChainState::move_tip()              -> Undo, Connect, Finish (commit_reorg_step() each)
\*   - ChainState::resume_reorganization() -> Resume       (at start, and before the next block)
\*
\* Several branches start at one fork point. The first one is active at the start. Every block has
\* one unit of work. Block number bad[b] of branch b breaks a rule that can only be checked once
\* its parent is connected (0: none does).
\*
\* Not modelled: checkpoints, and the refusal to store unrequested blocks with little work. The
\* model assumes that sync offers a heavier stored branch again if a crash came before the switch
\* (Reoffer). A reorg that fits into one write skips the states in between.
\*
\* Promises:
\*   1. OneBranchActive:         Blocks of two branches are never active together.
\*   2. NoInvalidBlockActive:    A block that breaks a rule is never connected.
\*   3. NeverSettlesOnLessWork:  A node that is left with less work than before knows, also after
\*                               a crash or a failed write, that it has to go on.
\*   4. MostWorkWins:            A node with nothing left to do is on the valid chain with the
\*                               most work.

EXTENDS Naturals

CONSTANTS
  JournalSteps,    \* TRUE (fixed): each step of a long reorg records on disk what is left to do
  ReturnToOrigin,  \* TRUE (fixed): after an invalid block, go back if the origin has more work
  CheckContext,    \* TRUE (fixed): a block of the branch is checked again before it is connected
  UndoFirst        \* TRUE (fixed): the old branch is undone before the new one is connected

VARIABLES
  stored,   \* [branch -> number of its blocks on disk]
  bad,      \* [branch -> its first invalid block, 0 if there is none]
  known,    \* [branch -> the node has found out about `bad`], in memory only
  on,       \* [branch -> number of its active blocks]
  goal,     \* the reorg that is under way, in memory only
  journal,  \* the reorg recorded on disk (REORG_JOURNAL_KEY)
  settled,  \* most work the node ever had with no reorg under way
  up        \* the node is running

vars == <<stored, bad, known, on, goal, journal, settled, up>>

Branches == 1..3
MaxLen == <<3, 4, 4>>

NoGoal == [to |-> 0, toH |-> 0, from |-> 0, fromH |-> 0]

Work == on[1] + on[2] + on[3]

Active == CHOOSE b \in Branches : on[b] > 0

Init ==
  /\ stored = <<2, 0, 0>>
  /\ bad \in {<<0, x, y>> : x \in 0..4, y \in {0, 1, 4}}
  /\ known = <<FALSE, FALSE, FALSE>>
  /\ on = <<2, 0, 0>>
  /\ goal = NoGoal
  /\ journal = NoGoal
  /\ settled = 2
  /\ up = TRUE

Idle == up /\ goal = NoGoal /\ journal = NoGoal

SwitchTo(b, height) == [to |-> b, toH |-> height, from |-> Active, fromH |-> Work]

\* The node handles blocks one at a time and finishes a reorg first. A block known to be invalid
\* and its descendants are refused.
ReceiveBlock(b) ==
  LET n == stored[b] + 1 IN
  /\ Idle
  /\ n <= MaxLen[b]
  /\ ~(known[b] /\ n >= bad[b])
  /\ IF on[b] = stored[b] /\ on[b] > 0 THEN
       \* The block extends the active chain: checked, stored and connected in one transaction.
       IF n = bad[b] /\ CheckContext THEN
         /\ known' = [known EXCEPT ![b] = TRUE]
         /\ UNCHANGED <<stored, on, goal, settled>>
       ELSE
         /\ stored' = [stored EXCEPT ![b] = n]
         /\ on' = [on EXCEPT ![b] = n]
         /\ settled' = IF Work + 1 > settled THEN Work + 1 ELSE settled
         /\ UNCHANGED <<known, goal>>
     ELSE
       /\ stored' = [stored EXCEPT ![b] = n]
       /\ goal' = IF n > Work THEN SwitchTo(b, n) ELSE NoGoal
       /\ UNCHANGED <<known, on, settled>>
  /\ UNCHANGED <<bad, journal, up>>

\* Blocks of branch b that the node has no reason to refuse
Candidate(b) == IF known[b] /\ bad[b] <= stored[b] THEN bad[b] - 1 ELSE stored[b]

\* A heavier branch was stored, but the node stopped before it could switch.
Reoffer(b) ==
  /\ Idle
  /\ Candidate(b) > Work
  /\ goal' = SwitchTo(b, Candidate(b))
  /\ UNCHANGED <<stored, bad, known, on, journal, settled, up>>

Resume ==
  /\ up
  /\ goal = NoGoal
  /\ journal # NoGoal
  /\ goal' = journal
  /\ UNCHANGED <<stored, bad, known, on, journal, settled, up>>

BadAhead == bad[goal.to] # 0 /\ bad[goal.to] <= goal.toH
ToUndo == {b \in Branches : b # goal.to /\ on[b] > 0}
Reached == ToUndo = {} /\ on[goal.to] = goal.toH

\* One transaction: the tip, the UTXO set and the journal change together.
Commit(newOn) ==
  LET done == newOn[goal.to] = goal.toH /\ \A b \in Branches \ {goal.to} : newOn[b] = 0
      work == newOn[1] + newOn[2] + newOn[3]
  IN
  /\ on' = newOn
  /\ goal' = IF done THEN NoGoal ELSE goal
  /\ journal' = IF done \/ ~JournalSteps THEN NoGoal ELSE goal
  /\ settled' = IF done /\ work > settled THEN work ELSE settled
  /\ UNCHANGED <<stored, bad, known, up>>

Undo ==
  /\ up
  /\ goal # NoGoal
  /\ ~(known[goal.to] /\ BadAhead)
  /\ \E b \in ToUndo : Commit([on EXCEPT ![b] = @ - 1])

Connect ==
  LET n == on[goal.to] + 1 IN
  /\ up
  /\ goal # NoGoal
  /\ ~(known[goal.to] /\ BadAhead)
  /\ UndoFirst => ToUndo = {}
  /\ n <= goal.toH
  /\ CheckContext => n # bad[goal.to]
  /\ Commit([on EXCEPT ![goal.to] = n])

\* The tip is already where the reorg has to end; only the journal goes away.
Finish ==
  /\ up
  /\ goal # NoGoal
  /\ Reached
  /\ Commit(on)

\* The branch has an invalid block, found now or known before. The journal still names the old
\* target until the next write.
Retarget ==
  /\ up
  /\ goal # NoGoal
  /\ CheckContext
  /\ BadAhead
  /\ known[goal.to] \/ (ToUndo = {} /\ on[goal.to] + 1 = bad[goal.to])
  /\ known' = [known EXCEPT ![goal.to] = TRUE]
  /\ goal' = IF bad[goal.to] - 1 > goal.fromH \/ ~ReturnToOrigin
               THEN [goal EXCEPT !.toH = bad[goal.to] - 1]
               ELSE [goal EXCEPT !.to = goal.from, !.toH = goal.fromH]
  /\ UNCHANGED <<stored, bad, on, journal, settled, up>>

\* A write fails and the node keeps running. The next block resumes from the journal.
Fault ==
  /\ up
  /\ goal # NoGoal
  /\ goal' = NoGoal
  /\ UNCHANGED <<stored, bad, known, on, journal, settled, up>>

Crash ==
  /\ up
  /\ up' = FALSE
  /\ goal' = NoGoal
  /\ known' = <<FALSE, FALSE, FALSE>>
  /\ UNCHANGED <<stored, bad, on, journal, settled>>

Restart ==
  /\ ~up
  /\ up' = TRUE
  /\ UNCHANGED <<stored, bad, known, on, goal, journal, settled>>

Next ==
  \/ \E b \in Branches : ReceiveBlock(b)
  \/ \E b \in Branches : Reoffer(b)
  \/ Resume
  \/ Undo
  \/ Connect
  \/ Finish
  \/ Retarget
  \/ Fault
  \/ Crash
  \/ Restart

Spec == Init /\ [][Next]_vars

Goals == [to : 0..3, toH : 0..4, from : 0..3, fromH : 0..4]

TypeOK ==
  /\ \A b \in Branches :
       /\ stored[b] \in 0..MaxLen[b]
       /\ bad[b] \in 0..MaxLen[b]
       /\ known[b] \in BOOLEAN
       /\ on[b] \in 0..stored[b]
  /\ goal \in Goals
  /\ journal \in Goals
  /\ settled \in 2..4
  /\ up \in BOOLEAN

OneBranchActive == \A b, c \in Branches : b # c => on[b] = 0 \/ on[c] = 0

NoInvalidBlockActive == \A b \in Branches : bad[b] # 0 => on[b] < bad[b]

NeverSettlesOnLessWork == (goal = NoGoal /\ journal = NoGoal) => Work >= settled

Valid(b) == IF bad[b] = 0 \/ bad[b] > stored[b] THEN stored[b] ELSE bad[b] - 1

MostWorkWins ==
  (Idle /\ \A b \in Branches : Candidate(b) <= Work)
    => \A b \in Branches : Valid(b) <= Work
====
