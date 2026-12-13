----------------------------- MODULE Apply --------------------------------
EXTENDS Naturals
\* The confirmed device is A. A slot can change before or after open.
\* An incremental image depends on parent and full. An existing scratch
\* file may itself be a dependency. Crash drops an unpublished new file.
CONSTANTS BindHandle, CheckAncestors, ExclusiveTemp
VARIABLES slot, handle, written, output, temp, phase, intact
vars == <<slot, handle, written, output, temp, phase, intact>>
Init == /\ slot = "A" /\ handle = "none" /\ written = "none"
        /\ output \in {"full", "parent", "new"}
        /\ temp \in {"full", "parent", "free"}
        /\ phase = "plan" /\ intact = TRUE
Swap == /\ slot' \in {"A", "B", "unknown"}
        /\ UNCHANGED <<handle, written, output, temp, phase, intact>>
Open == /\ handle = "none" /\ handle' = slot
        /\ UNCHANGED <<slot, written, output, temp, phase, intact>>
Write == /\ handle # "none" /\ (BindHandle => handle = "A")
         /\ written' = handle
         /\ UNCHANGED <<slot, handle, output, temp, phase, intact>>
Create == /\ phase = "plan" /\ output # "parent"
          /\ (CheckAncestors => output # "full")
          /\ (ExclusiveTemp => temp = "free")
          /\ phase' = "writing" /\ intact' = (intact /\ temp = "free")
          /\ UNCHANGED <<slot, handle, written, output, temp>>
Verify == /\ phase = "writing" /\ phase' = "verified"
          /\ UNCHANGED <<slot, handle, written, output, temp, intact>>
Publish == /\ phase = "verified" /\ phase' = "published"
           /\ intact' = (intact /\ output = "new")
           /\ UNCHANGED <<slot, handle, written, output, temp>>
Crash == /\ phase \in {"writing", "verified"} /\ phase' = "plan"
         /\ UNCHANGED <<slot, handle, written, output, temp, intact>>
Spec == Init /\ [][Swap \/ Open \/ Write \/ Create \/ Verify \/ Publish \/ Crash]_vars
Confirmed == written \in {"none", "A"}
ChainIntact == intact
=============================================================================
