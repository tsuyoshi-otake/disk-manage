------------------------------ MODULE Alloc ------------------------------
(* Model of the allocate composite (src/alloc.rs run / resize_step / move_step,
   src/win.rs winre_set): a fixed list of steps — reagentc /disable, shrink the
   donor, journaled moves, extend the target, reagentc /enable — run one at a
   time from a durable composite journal (`done`, plus the engine journal
   `inner` of the move in flight). Power can fail at any point (bounded by
   MaxCrashes); after a crash the whole composite is started again from the
   journal (`allocate --resume`, or the PreOS run). Each move is abstracted to
   what PartMove.tla proves about it: "src", "moving" (only `inner` knows where
   its copy stands) or "dst", and the engine journals itself before Hide and
   clears `inner` only after Finish.

   Every step can thus be cut off between doing its work and the composite
   journaling it, and must then be redone against a disk that already shows the
   result: resize_step accepts an already-right size, move_step a partition
   already at its goal ("finished behind the journal's back"), winre_set a WinRE
   state reagentc /info already reports. The Bug* configs drop one of those.  *)
EXTENDS Naturals, Sequences

CONSTANTS Kinds,        \* the plan: a sequence over {"winre_off", "shrink", "move", "extend", "winre_on"}
          MaxCrashes,
          JournalFirst, \* TRUE: run() saves the journal before the first step's mutation
          ResizeRedo,   \* TRUE: resize_step accepts a partition already at its new length
          MoveRedo,     \* TRUE: move_step accepts a partition already at its goal
          WinreRedo     \* TRUE: winre_set accepts the state /info already shows

\* plans the configs pick (`Kinds <- PlanWinre`): alloc::plan's shapes
PlanWinre == <<"winre_off", "shrink", "move", "move", "extend", "winre_on">>
PlanFree == <<"move", "move", "extend">>      \* the gap covers it: no shrink
PlanShrink == <<"shrink", "move", "extend">>
PlanMove == <<"move", "extend">>
PlanWinreMove == <<"winre_off", "move", "winre_on">>

N == Len(Kinds)
Steps == 1..N

VARIABLES eff,      \* step -> "before" | "moving" | "after"   (its effect on disk / WinRE)
          jexists,  \* the composite journal file
          done,     \* its `done`
          inner,    \* its `inner`: the engine journal of the move at step done + 1
          pc,       \* "idle" | "start" | "do" | "save" | "refused" | "end"
          crashes

vars == <<eff, jexists, done, inner, pc, crashes>>

Init == /\ eff = [i \in Steps |-> "before"]
        /\ jexists = FALSE /\ done = 0 /\ inner = FALSE
        /\ pc = "start" /\ crashes = 0

cur == done + 1

\* run(): the journal is written (again) before anything else
Start == /\ pc = "start"
         /\ jexists' = TRUE /\ pc' = IF done < N THEN "do" ELSE "end"
         /\ UNCHANGED <<eff, done, inner, crashes>>

\* the unsafe order: the first step's work before its durable record
EarlyWork == /\ ~JournalFirst /\ pc = "start" /\ ~jexists /\ eff[1] = "before"
             /\ eff' = [eff EXCEPT ![1] = IF Kinds[1] = "move" THEN "moving" ELSE "after"]
             /\ UNCHANGED <<jexists, done, inner, pc, crashes>>

\* a non-move step: redo is refused unless the step accepts its own result
Simple == /\ pc = "do" /\ Kinds[cur] # "move"
          /\ LET redo == eff[cur] = "after"
                 ok == ~redo \/ IF Kinds[cur] \in {"shrink", "extend"} THEN ResizeRedo ELSE WinreRedo
             IN IF ok THEN eff' = [eff EXCEPT ![cur] = "after"] /\ pc' = "save"
                      ELSE pc' = "refused" /\ UNCHANGED eff
          /\ UNCHANGED <<jexists, done, inner, crashes>>

\* move_step without `inner`: plan from the disk (journal inner, then Hide) or
\* recognise a finished move; a MOVING partition without `inner` is refused
MoveStart == /\ pc = "do" /\ Kinds[cur] = "move" /\ ~inner
             /\ CASE eff[cur] = "before" -> /\ inner' = TRUE /\ eff' = [eff EXCEPT ![cur] = "moving"]
                                            /\ UNCHANGED pc
                  [] eff[cur] = "after"  -> /\ pc' = IF MoveRedo THEN "save" ELSE "refused"
                                            /\ UNCHANGED <<inner, eff>>
                  [] OTHER               -> pc' = "refused" /\ UNCHANGED <<inner, eff>>
             /\ UNCHANGED <<jexists, done, crashes>>

\* the engine resumes from `inner` and finishes (Finish, then `inner` cleared)
MoveFinish == /\ pc = "do" /\ Kinds[cur] = "move" /\ inner /\ eff[cur] = "moving"
              /\ eff' = [eff EXCEPT ![cur] = "after"]
              /\ UNCHANGED <<jexists, done, inner, pc, crashes>>

MoveClear == /\ pc = "do" /\ Kinds[cur] = "move" /\ inner /\ eff[cur] = "after"
             /\ inner' = FALSE /\ pc' = "save"
             /\ UNCHANGED <<eff, jexists, done, crashes>>

\* j.done += 1; j.inner = None; store.save — then the next step, or remove the journal
Save == /\ pc = "save"
        /\ done' = done + 1 /\ inner' = FALSE
        /\ pc' = IF done + 1 < N THEN "do" ELSE "end"
        /\ UNCHANGED <<eff, jexists, crashes>>

Finish == /\ pc = "end" /\ jexists
          /\ jexists' = FALSE /\ done' = 0
          /\ UNCHANGED <<eff, inner, pc, crashes>>

\* power loss anywhere; the user / PreOS starts the composite again from the
\* journal. Without a journal only an untouched disk is a clean restart (the
\* command is simply run again); a touched one has nothing to resume from.
Crash == /\ (pc \in {"start", "do", "save"} \/ (pc = "end" /\ jexists)) /\ crashes < MaxCrashes
         /\ pc' = IF jexists \/ \A i \in Steps : eff[i] = "before" THEN "start" ELSE "lost"
         /\ crashes' = crashes + 1
         /\ UNCHANGED <<eff, jexists, done, inner>>

Next == Start \/ EarlyWork \/ Simple \/ MoveStart \/ MoveFinish \/ MoveClear \/ Save \/ Finish \/ Crash
        \/ (pc \in {"refused", "lost"} /\ UNCHANGED vars)
        \/ (pc = "end" /\ ~jexists /\ UNCHANGED vars)

Progress == Start \/ EarlyWork \/ Simple \/ MoveStart \/ MoveFinish \/ MoveClear \/ Save \/ Finish

\* the run keeps going (power comes back and the composite is started again)
Spec == Init /\ [][Next]_vars /\ WF_vars(Progress)

-----------------------------------------------------------------------------
TypeOK == /\ eff \in [Steps -> {"before", "moving", "after"}]
          /\ done \in 0..N /\ inner \in BOOLEAN /\ jexists \in BOOLEAN
          /\ pc \in {"start", "do", "save", "refused", "end", "lost"}

\* the journal is never behind the disk by more than the step in flight, and
\* never ahead of it
Sound == jexists => /\ \A i \in Steps : i <= done => eff[i] = "after"
                    /\ \A i \in Steps : i > done + 1 => eff[i] = "before"

\* a half-moved partition always has the engine journal that knows its copy
NoOrphan == \A i \in Steps : eff[i] = "moving" => (jexists /\ inner /\ done + 1 = i)

\* a resume never refuses a disk its own composite left behind
NeverRefused == pc # "refused"

\* every change to the disk is covered by a journal until all steps are done
Covered == (\E i \in Steps : eff[i] # "before") /\ ~(\A i \in Steps : eff[i] = "after") => jexists

Completes == <>(\A i \in Steps : eff[i] = "after") /\ <>[](~jexists)
=============================================================================
