------------------------------ MODULE PreOS ------------------------------
(* Model of the PreOS session (src/main.rs preos_reserve / preos_cancel /
   preos_rearm / preos_run_inner / preos_self_arm, src/preos.rs, the alloc::run
   composite runner). One queue of N steps — `move --preos` queues one Move;
   `allocate --preos` (#86) queues the composite it cannot do online (the
   donor's Shrink runs on the host while the queue is reserved and is recorded
   in the done prefix — the model's steps are what the image runs: Moves and
   the direct Extend. A Winre* bracket can never be queued: reagentc does not
   exist in PreOS).
   Each step is abstracted the same way: a partition is "src", "moving", or
   "dst". For a Move, "moving" is the MOVING type + masked boot sectors that
   PartMove.tla proves finishable from the engine journal (jinner). For an
   Extend it is the run-in-progress state the resize leaves if cut —
   a half-resized volume Windows cannot boot from either (the model keeps the
   inner journal set for it too; NoOrphanMove is then conservative, since a
   real resize makes no MOVING type and no inner). Step SysStep (0 = none)
   works on the running Windows' own C: — moves it or resizes it — which
   Windows cannot boot from while it is "moving".

   Power can fail at any point (bounded by MaxCrashes); the one-shot
   `bcdedit /bootsequence` entry is consumed by the boot that uses it.

   With SelfArm, each PreOS boot counts itself (boots.txt) and, below
   MaxBoots, arms the next restart back into PreOS; the run's end disarms.
   With Fallback (#63), the staged image (at any boot count) also makes its
   entry {bootmgr}'s default before the step that works on C: (default.txt keeps
   the old one) and gives it back once that step is done or the run ends: a
   power loss while WinPE boots, or past the boot limit, then still comes
   back to PreOS instead of to a Windows that cannot start.

   A run that ends ok deletes the staged image itself (#75: it may sit on the
   user's data partition), only after the result and the unqueue: nothing can
   boot it or re-arm it any more by then (ImageWhileNeeded).

   A "shut down" with fast startup on hibernates Windows (#99): its kernel,
   resumed, trusts the partition table and file-system caches in its memory
   over the disk, so PreOS must not write while it sleeps (NoWriteUnderHiber).
   Whether bootmgr then resumes Windows or honours the one-shot is not known
   (the VM test records which), so both are allowed. With HiberCheck,
   preos-run refuses before its first write and reboots.                     *)
EXTENDS Naturals

CONSTANTS N,           \* steps in the queue
          SysStep,     \* the step that works on C: — moves or resizes it (0 = none)
          MaxCrashes,
          HasMedia,    \* TRUE: the user has `partmove media` WinPE media to boot
          CancelGuard, \* TRUE: `preos --cancel` refuses while a move is in flight
          AllowCancel, \* FALSE: the user never cancels (for the liveness check)
          Failures,    \* FALSE: no step fails, only power losses (for the liveness check)
          SelfArm,     \* TRUE: PreOS re-arms its own next boot (preos_self_arm)
          MaxBoots,    \* preos::MAX_BOOTS
          CrashBeforeArm, \* TRUE: power can also fail while WinPE itself boots, before
                          \* preos-run re-arms (the one-shot is already consumed)
          Fallback,    \* TRUE: PreOS pins the boot default while C: moves (preos_pin)
          UnstageEarly, \* TRUE (bug): the image is deleted as soon as the steps are done
          HiberCheck   \* TRUE: preos-run refuses under a hibernated Windows (#99)

Steps == 1..N

VARIABLES part,      \* step -> "src" | "moving" | "dst"           (disk)
          queue,     \* queue.txt present                            (queue site)
          jexists,   \* journal.txt present
          jdone,     \* its `done`: steps finished
          jinner,    \* its embedded engine journal: a move in flight
          result,    \* result.txt: "none" | "ok" | "failed"
          boots,     \* boots.txt: PreOS boots of the current run
          state,     \* %ProgramData% preos-state.txt present        (C:)
          armed,     \* {bootmgr} bootsequence set
          fallback,  \* {bootmgr} default is the staged entry (default.txt saved)
          boot,      \* "windows" | "preos" | "media" | "off" | "stuck"
          pc,        \* PreOS process: "idle" | "run" | "step" | "result" | "unqueue" | "unstage" | "end"
          cur,       \* the step the PreOS process is on
          crashes,
          image,     \* the staged preos.wim present                 (WinRE / C: / data partition)
          hiber      \* Windows is hibernated: hiberfil.sys holds its kernel

vars == <<part, queue, jexists, jdone, jinner, result, boots, state, armed, fallback, boot, pc, cur, crashes, image, hiber>>

\* Windows can come up unless the partition it lives on is mid-step
Bootable == SysStep = 0 \/ part[SysStep] # "moving"

\* C: is mid-step (Bootable negated, as an IF: as a conjunct of an action TLC
\* would split Bootable's \/ and read part[0] when SysStep = 0)
SysMidStep == IF SysStep = 0 THEN FALSE ELSE part[SysStep] = "moving"

Init == /\ part = [i \in Steps |-> "src"]
        /\ queue = FALSE /\ jexists = FALSE /\ jdone = 0 /\ jinner = FALSE
        /\ result = "none" /\ boots = 0 /\ state = FALSE /\ armed = FALSE /\ fallback = FALSE
        /\ boot = "windows" /\ pc = "idle" /\ cur = 0 /\ crashes = 0 /\ image = FALSE
        /\ hiber = FALSE

-----------------------------------------------------------------------------
(* Host side, in the running Windows *)

\* move/allocate --preos --apply: queue, state file, staged image, armed (rolled
\* back as a whole on failure, so modelled as one step); refused while any
\* queue exists
Reserve == /\ boot = "windows" /\ ~state /\ \A i \in Steps : part[i] = "src"
           /\ queue' = TRUE /\ state' = TRUE /\ armed' = TRUE /\ image' = TRUE
           /\ UNCHANGED <<part, jexists, jdone, jinner, result, boots, boot, pc, cur, crashes, fallback, hiber>>

\* preos --cancel: preos_cleanup removes the whole queue directory (queue,
\* journal, result, boots), deletes the staged image and disarms
Cancel == /\ AllowCancel /\ boot = "windows" /\ state
          /\ CancelGuard => ~(jexists /\ jinner)
          /\ queue' = FALSE /\ jexists' = FALSE /\ jdone' = 0 /\ jinner' = FALSE
          /\ result' = "none" /\ boots' = 0 /\ state' = FALSE /\ armed' = FALSE /\ fallback' = FALSE
          /\ image' = FALSE
          /\ UNCHANGED <<part, boot, pc, cur, crashes, hiber>>

\* preos --rearm: only while no result exists (an interrupted run, or a boot
\* that refused a hibernated Windows — it wrote none); with the guard, also
\* after a failed run that left a move in flight (result.txt removed). A
\* person re-arming starts a fresh boot count.
Rearm == /\ boot = "windows" /\ state /\ queue /\ ~armed
         /\ \/ result = "none"
            \* rearm_plan also accepts a still-valid queue after the interrupted
            \* step finished on media. This model has no external layout changes.
            \/ CancelGuard /\ result = "failed"
         /\ armed' = TRUE /\ result' = "none" /\ boots' = 0
         /\ UNCHANGED <<part, queue, jexists, jdone, jinner, state, boot, pc, cur, crashes, fallback, image, hiber>>

\* a restart: the one-shot entry wins once, else the default (pinned, or Windows)
Restart == /\ boot = "windows"
           /\ boot' = (IF armed \/ fallback THEN "preos" ELSE "windows")
           /\ pc' = (IF armed \/ fallback THEN "run" ELSE "idle")
           /\ armed' = FALSE
           /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, boots, state, cur, crashes, fallback, image, hiber>>

\* "shut down" with fast startup on: Windows hibernates its kernel instead of
\* closing (#99). Counted like a crash, so the liveness check terminates
HiberShutdown == /\ boot = "windows" /\ crashes < MaxCrashes
                 /\ boot' = "off" /\ hiber' = TRUE /\ crashes' = crashes + 1
                 /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, boots, state, armed, pc, cur, fallback, image>>

\* power-on after a crash, a shut down, or PreOS's `wpeutil reboot`: the
\* one-shot entry wins once, else the default (pinned, or Windows, resumed if
\* it was hibernated). A hibernated Windows may also be resumed over the
\* one-shot — and whether the one-shot survives that is not known either
PowerOn == /\ boot = "off"
           /\ \/ /\ armed \/ fallback
                 /\ boot' = "preos" /\ pc' = "run" /\ armed' = FALSE
                 /\ UNCHANGED hiber
              \/ /\ ~armed /\ ~fallback
                 /\ boot' = (IF Bootable THEN "windows" ELSE "stuck") /\ pc' = "idle"
                 /\ armed' = FALSE /\ hiber' = FALSE
              \/ /\ hiber /\ (armed \/ fallback)
                 /\ boot' = (IF Bootable THEN "windows" ELSE "stuck") /\ pc' = "idle"
                 /\ armed' \in {armed, FALSE} /\ hiber' = FALSE
           /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, boots, state, cur, crashes, fallback, image>>

\* Windows does not start: the user boots the WinPE media and runs preos-run
MediaBoot == /\ boot = "stuck" /\ HasMedia
             /\ boot' = "media" /\ pc' = "run"
             /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, boots, state, armed, cur, crashes, fallback, image, hiber>>

-----------------------------------------------------------------------------
(* PreOS side: preos_run_inner (the staged image, or the media by hand) *)

InPE == boot \in {"preos", "media"}

\* preos_hibernation + hibernation_refusal (#99): with a queue to run and a
\* hibernated Windows, the run stops before its first write — except while
\* the boot default is pinned here (every boot would come back to refuse
\* again) or C: is mid-step (no Windows could start to re-arm it). Neither
\* exemption ever meets a hibernated Windows: the boot that pinned or began
\* the step passed this check, and no Windows has run since (NoWriteUnderHiber)
Exempt == fallback \/ SysMidStep
Refuses == HiberCheck /\ queue /\ hiber /\ ~Exempt

\* find the queue; count this boot and (staged image only, below the limit)
\* arm the next restart back here; resume from journal.txt if there is one
RunStart == /\ InPE /\ pc = "run"
            /\ IF ~queue
                  THEN pc' = "end" /\ cur' = cur /\ fallback' = FALSE /\ UNCHANGED <<boots, armed, image>>
                  ELSE /\ ~Refuses
                       /\ cur' = IF jexists THEN jdone + 1 ELSE 1
                       /\ pc' = "step"
                       /\ boots' = boots + 1
                       /\ armed' = (armed \/ (SelfArm /\ boot = "preos" /\ boots + 1 < MaxBoots))
                       /\ fallback' = fallback
            /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, state, boot, crashes, image, hiber>>

\* the refusal: nothing written (no boots.txt, no re-arm, no log, no result —
\* the queue volume is one the hibernated Windows had mounted), then reboot;
\* that Windows resumes onto the disks it left, and the user re-arms
HiberRefuse == /\ InPE /\ pc = "run" /\ Refuses
               /\ boot' = "off" /\ pc' = "idle"
               /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, boots, state, armed, cur, crashes, fallback, image, hiber>>

\* the same no-op boot for the refusal's other causes (another Windows
\* hibernated or unreadable, an encrypted or uninventoried disk nothing
\* checked, the system volume unreadable); counted like a crash (a cause that
\* persists is the user's to clear). While pinned only the reserving Windows'
\* own volume is exempt: another Windows may have hibernated after the pin,
\* and the pin brings the next boot back here, so its refusal stands. Mid-step
\* without the pin everything stays exempt: the next boot would go to the
\* Windows on the half-moved C: (SysMoveSelfArm's Completes)
HiberRefuseOther == /\ HiberCheck /\ InPE /\ pc = "run" /\ queue /\ (fallback \/ ~SysMidStep) /\ crashes < MaxCrashes
                    /\ boot' = "off" /\ pc' = "idle" /\ crashes' = crashes + 1
                    /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, boots, state, armed, cur, fallback, image, hiber>>

\* one step of alloc::run: the durable journal exists before the first mutation;
\* a step whose partition already sits at its goal is done "behind the journal's
\* back"; otherwise it starts / resumes — a Move's Hide makes it "moving", an
\* Extend's run is its own "moving" (no MOVING type, but just as
\* unbootable mid-write) ...
\* booted from the staged entry (bcd_self_entry); the media has none to pin
Staged == SelfArm /\ boot = "preos"

\* preos_pin, in on_step before the C: step (move or resize alike): save the
\* old default, then set ours. A resumed step finds the pin already in place.
PinBoot == /\ Fallback /\ InPE /\ pc = "step" /\ cur = SysStep /\ cur <= N
           /\ part[cur] # "dst" /\ Staged /\ ~fallback
           /\ fallback' = TRUE
           /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, boots, state, armed, boot, pc, cur, crashes, image, hiber>>

StepBegin == /\ InPE /\ pc = "step" /\ cur <= N /\ part[cur] # "dst"
             /\ (Fallback /\ cur = SysStep /\ Staged) => fallback
             /\ jexists' = TRUE /\ jdone' = cur - 1 /\ jinner' = TRUE
             /\ part' = [part EXCEPT ![cur] = "moving"]
             /\ UNCHANGED <<queue, result, boots, state, armed, boot, pc, cur, crashes, fallback, image, hiber>>

\* ... and finishes it (Finish + journal save with done + 1, inner cleared)
StepFinish == /\ InPE /\ pc = "step" /\ cur <= N /\ part[cur] = "moving" /\ jinner
              /\ part' = [part EXCEPT ![cur] = "dst"]
              /\ jdone' = cur /\ jinner' = FALSE /\ cur' = cur + 1
              /\ fallback' = (fallback /\ cur # SysStep)
              /\ UNCHANGED <<queue, jexists, result, boots, state, armed, boot, pc, crashes, image, hiber>>

StepSkip == /\ InPE /\ pc = "step" /\ cur <= N /\ part[cur] = "dst"
            /\ jexists' = TRUE /\ jdone' = cur /\ jinner' = FALSE /\ cur' = cur + 1
            /\ fallback' = (fallback /\ cur # SysStep)
            /\ UNCHANGED <<part, queue, result, boots, state, armed, boot, pc, crashes, image, hiber>>

\* all steps done: alloc::run removes the journal; the run's end disarms, unpins
\* and drops boots.txt before the result is written
StepsDone == /\ InPE /\ pc = "step" /\ cur > N
             /\ jexists' = FALSE /\ jdone' = 0 /\ jinner' = FALSE /\ pc' = "result"
             /\ armed' = FALSE /\ boots' = 0 /\ fallback' = FALSE
             /\ image' = (image /\ ~UnstageEarly)
             /\ UNCHANGED <<part, queue, result, state, boot, cur, crashes, hiber>>

WriteResult == /\ InPE /\ pc = "result" /\ result' = "ok" /\ pc' = "unqueue"
               /\ UNCHANGED <<part, queue, jexists, jdone, jinner, boots, state, armed, boot, cur, crashes, fallback, image, hiber>>

Unqueue == /\ InPE /\ pc = "unqueue" /\ queue' = FALSE /\ pc' = IF UnstageEarly THEN "end" ELSE "unstage"
           /\ UNCHANGED <<part, jexists, jdone, jinner, result, boots, state, armed, boot, cur, crashes, fallback, image, hiber>>

\* preos_unstage: the run is over and reported; the image (in RAM by now) goes
Unstage == /\ InPE /\ pc = "unstage" /\ image' = FALSE /\ pc' = "end"
           /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, boots, state, armed, boot, cur, crashes, fallback, hiber>>

\* every exit path reboots back to Windows (wpeutil reboot)
Reboot == /\ InPE /\ pc = "end" /\ boot' = "off" /\ pc' = "idle"
          /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, boots, state, armed, cur, crashes, fallback, image, hiber>>

\* power loss / reset anywhere (in Windows it changes nothing durable)
Crash == /\ boot \in {"windows", "preos", "media"} /\ crashes < MaxCrashes
         /\ (InPE /\ pc = "run") => CrashBeforeArm
         /\ boot' = "off" /\ pc' = "idle" /\ crashes' = crashes + 1
         /\ UNCHANGED <<part, queue, jexists, jdone, jinner, result, boots, state, armed, cur, fallback, image, hiber>>

\* a step fails (validation refused, I/O error): disarm, then result.txt says
\* failed, the journal stays as it is; counted against the crash budget so
\* runs end
StepFail == /\ Failures /\ InPE /\ pc = "step" /\ crashes < MaxCrashes
            /\ result' = "failed" /\ pc' = "end" /\ crashes' = crashes + 1
            /\ armed' = FALSE /\ boots' = 0 /\ fallback' = FALSE
            /\ UNCHANGED <<part, queue, jexists, jdone, jinner, state, boot, cur, image, hiber>>

PEStep == RunStart \/ HiberRefuse \/ PinBoot \/ StepBegin \/ StepFinish \/ StepSkip \/ StepsDone \/ WriteResult \/ Unqueue \/ Unstage \/ Reboot

\* (stuck without media: nothing more happens)
\* A read/mount can fail even though journal.txt is present. Each failure
\* consumes one fault, so the next attempt can read the same checkpoint.
\* A failed PE run disarms as in StepFail. The live case injects this
\* during a move (rearm or media available), not after a completed step.
ReadBug == "none"
LoseOnResume == "resume"
LoseOnCancel == "cancel"
ReadFailure ==
    /\ jexists /\ queue /\ crashes < MaxCrashes
    /\ crashes' = crashes + 1
    /\ UNCHANGED <<part, state, boot, cur, image, hiber>>
    /\ \/ /\ AllowCancel /\ boot = "windows" /\ state
          /\ UNCHANGED <<result, pc, boots, armed, fallback>>
          /\ IF ReadBug = "cancel"
                THEN /\ queue' = FALSE /\ jexists' = FALSE /\ jdone' = 0 /\ jinner' = FALSE
                ELSE UNCHANGED <<queue, jexists, jdone, jinner>>
       \/ /\ InPE /\ pc = "run" /\ ~Refuses /\ (Failures \/ (HasMedia /\ jinner))
          /\ result' = "failed" /\ pc' = "end"
          /\ armed' = FALSE /\ boots' = 0 /\ fallback' = FALSE
          /\ UNCHANGED <<queue, jexists>>
          /\ IF ReadBug = "resume"
                THEN jdone' = 0 /\ jinner' = FALSE
                ELSE UNCHANGED <<jdone, jinner>>

Next == ReadFailure \/ Reserve \/ Cancel \/ Rearm \/ Restart \/ HiberShutdown \/ PowerOn \/ MediaBoot \/ PEStep \/ StepFail \/ Crash
        \/ HiberRefuseOther
        \/ (boot = "stuck" /\ UNCHANGED vars)

\* fairness: PreOS runs to its end, power comes back, the user re-arms an
\* interrupted run and restarts, and boots the media when Windows will not start
Spec == Init /\ [][Next]_vars
        /\ WF_vars(PEStep) /\ WF_vars(PowerOn) /\ WF_vars(MediaBoot)
        /\ WF_vars(Rearm) /\ WF_vars(Restart)

-----------------------------------------------------------------------------
(* Safety *)

TypeOK == /\ part \in [Steps -> {"src", "moving", "dst"}]
          /\ jdone \in 0..N /\ cur \in 0..(N + 1)
          /\ result \in {"none", "ok", "failed"}
          /\ boot \in {"windows", "preos", "media", "off", "stuck"}
          /\ hiber \in BOOLEAN

\* a half-moved partition always has the journal that knows where its copy
\* stands: without it nothing can finish (or even safely undo) the move
NoOrphanMove == \A i \in Steps : part[i] = "moving" => (jexists /\ jinner /\ queue)

\* steps run in queue order, one at a time
InOrder == \A i, k \in Steps : (i < k /\ part[k] # "src") => part[i] = "dst"

\* a run reported ok really moved everything
ResultTrue == result = "ok" => \A i \in Steps : part[i] = "dst"

\* no boot loop: from the MaxBoots-th PreOS boot of a run on, nothing arms the
\* next one (only a person's --rearm, which restarts the count)
NoLoop == (InPE /\ pc \notin {"idle", "run"} /\ boots >= MaxBoots) => ~armed

\* the pin lives only while a C: move is queued and not yet done, and never
\* outlasts its run into Windows
PinScoped == /\ fallback => (Fallback /\ queue /\ SysStep # 0 /\ part[SysStep] # "dst")
             /\ boot = "windows" => ~fallback

\* the image is there whenever something could boot it: the one-shot, the pin, or a
\* --rearm of a queue that has no ok result yet
ImageWhileNeeded == /\ (armed \/ fallback) => image
                    /\ (state /\ queue /\ result # "ok") => image

\* ... and a run that ends ok takes it away (#75)
ImageGoneAfterOk == (InPE /\ pc = "end" /\ result = "ok") => ~image

\* #99: PreOS has written nothing (boots.txt, the re-arm, a step, the result)
\* while a Windows is hibernated — not even under the check's exemptions
NoWriteUnderHiber == (InPE /\ pc \notin {"idle", "run"}) => ~hiber

(* Liveness: once queued, the moves finish and Windows runs again *)
Completes == (queue /\ state) ~> (\A i \in Steps : part[i] = "dst") /\ boot = "windows"
=============================================================================
