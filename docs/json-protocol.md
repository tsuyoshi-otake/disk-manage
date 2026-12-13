# JSON protocol (`--json`)

The machine interface of `partmove` and `ssdclone`, for the GUI (`GUI-SPEC.md`, part A).

## General rules

- `--json` is a global flag; it may appear anywhere on the command line (the shared argument
  parser removes it with `--yes`/`--log` before the command sees its arguments). It switches
  stdout to machine output only:
  - **listing commands** print one JSON document;
  - **running commands** print JSON Lines: one event object per line.
- Every document has `"version": 1`. Every event has `"event": "<name>"`.
- No human text on stdout in `--json` mode. Text that cannot be a protocol event (the run-log
  path, disk identity blocks) goes to stderr.
- Human-readable strings (`message`, a check's `name`/`detail`/`fix`, warnings) are in the
  message language: `DISK_MANAGE_LANG=ja|en`, else the Windows display language (Japanese ->
  ja, anything else -> en). Keys, check `id`s, `code` values and enum strings never change with
  it; consumers must match on those, not on text.
- Sizes, offsets and byte counts are integers in **bytes**. Never formatted strings.
- Durations are integer seconds; `rate` fields are integer bytes/second.
- Field order is fixed as documented here (the emitter keeps insertion order), but consumers
  must not rely on it.
- `null` means "not applicable / could not be determined", never an omission.
- Exit codes: `0` success (a document listing errors per entry still exits 0 — the command
  itself succeeded); `1` the command failed (error document/event on stdout, same message on
  stderr); `2` command-line usage error (usage text on stderr, **not** JSON).

## Errors, warnings, `--apply`

- A failed listing command prints `{"version":1,"error":"<message>"}` and exits nonzero.
- A failed running command prints `{"event":"error","message":"<message>"}` as its last line
  and exits nonzero.
- Warnings print `{"event":"warning","message":"<message>"}`; the message is the same text the
  human interface prints (minus its `warning:` prefix).
- `--json --apply` requires `--yes`. Without it the command refuses with an error event and
  exit code 1 **before any disk is opened for writing** (the GUI does the confirmation itself
  and passes `--yes`).
- `progress` events are throttled to at most ~4 per second, plus always one at 100 %.

## `partmove disks --json`

Enumerates `\\.\PhysicalDrive0`–`\\.\PhysicalDrive63`, skipping numbers that do not exist.
Read-only. One document:

```json
{"version":1,"system_disk":0,"volumes_error":null,"disks":[
  {"number":0,"model":"KIOXIA-EXCERIA SATA SSD","serial":"143B63L3K0W5","bus":"SATA",
   "size":480103981056,"sector_size":512,"physical_sector_size":512,
   "style":"gpt","system":true,"virtual":false,"removable":false,
   "source_ok":true,"source_error":null,
   "target_ok":false,"target_error":"disk 0 holds the running Windows; it cannot be the target",
   "usable_start":17408,"usable_end":480103964160,
   "partitions":[
     {"number":1,"kind":"msr","type_guid":"e3c9e316-0b5c-4db8-817d-f92df00215ae",
      "type_name":"msr","name":"","id":"7bd7718d-46c5-42f4-8ca2-cc9cfe1a2c4b",
      "start":17408,"length":134217728,"attrs":"0x0000000000000000",
      "bitlocker":false,"volume":null},
     {"number":3,"kind":"basic","type_guid":"ebd0a0a2-b9e5-4433-87c0-68b6b72699c7",
      "type_name":"data","name":"Windows","id":"…",
      "start":240123904,"length":282947747840,"attrs":"0x0000000000000000",
      "bitlocker":false,
      "volume":{"path":"\\\\?\\Volume{…}\\","letters":["C:"],"label":"Windows",
                "fs":"NTFS","capacity":282947743744,"free":100000000000}}
   ],
   "error":null}
]}
```

Fields:

- `system_disk` (`number`, null when undetermined): the disk holding the running Windows.
- `volumes_error` (**addition** to GUI-SPEC): null, or why volume enumeration failed; the
  disks are still listed with `volume:null` everywhere.
- Per disk:
  - `number`, `model`, `serial`, `bus` (bus name, e.g. `"SATA"`, `"NVMe"`, `"USB"`,
    `"File Backed Virtual"` — adapter bus appended as `"X (adapter: Y)"` when it differs),
    `size`, `sector_size`, `physical_sector_size` (null when the device does not report it),
    `style` (`"gpt"`, `"mbr"`, `"raw"`, `"unknown"`),
    `system`, `virtual` (File Backed Virtual / VHD bus), `removable` (removable media flag
    or USB/SD/MMC bus).
  - `source_ok`/`source_error`: a valid partmove disk / clone source (basic GPT; the reason
    from `support::check_source` otherwise).
  - `target_ok`/`target_error`: a valid ssdclone target (not the system disk, basic disk,
    empty partition table; the reason otherwise).
  - `usable_start`/`usable_end`: GPT usable byte range; null on other styles.
  - `partitions`: every non-empty entry of the table, GPT or MBR (the home screen shows
    MBR disks' contents too); `[]` on a raw/unreadable table. GPT-only fields
    (`type_guid`, `id`, `name`, `attrs`) come out empty/zero on MBR entries.
  - `error`: null normally. A disk that exists but cannot be read at all is an entry
    `{"number":N,"error":"…"}` with no other fields — not a failure of the whole command.
- Per partition:
  - `number` (1-based), `kind` (`efi`, `msr`, `basic`, `recovery`, `moving`, `other`),
    `type_guid` (lower-case), `type_name` (`guid.rs`'s `type_name()`), `name` (GPT name, may
    be `""`), `id` (partition GUID), `start`, `length`, `attrs`, `bitlocker` (on-disk FVE
    signature; null when the first sector could not be read), `volume`.
  - `attrs` (**addition**): the GPT attribute bits as a hex string (`"0x8000000000000001"`,
    `"0x0000000000000000"`); a string because bits 60–63 do not survive a JS float. `0` on
    MBR entries.
  - `mbr_type`, `logical`, `active` (**addition**): on MBR entries, the type byte, whether
    the entry is a logical drive inside the extended partition, and the bootable flag —
    `null` on GPT entries (those three concepts do not exist there).
  - `volume`: null when Windows has no volume there; otherwise `path` (volume GUID path with
    trailing backslash), `letters` (drive letters only, e.g. `["C:"]`; folder mount points
    are not listed), `label`, `fs` (filesystem name, `""` when unreadable), `capacity`,
    `free` (bytes, null when unavailable).

## `partmove list <disk#> --json`

One document `{"version":1,"disk":{…},"volumes_error":null}` — the same disk object as a
`disks` entry, plus `"free":[{"start":…,"length":…}]`: gaps ≥ 1 MiB inside the usable range.
The command refuses disks partmove cannot work on (not basic GPT) with an error document.

```json
{"version":1,"disk":{"number":4,"model":"Lexar USB Flash Drive","…":"…",
  "partitions":[…],"free":[{"start":1048576,"length":2097152}],"error":null},
 "volumes_error":null}
```

## `partmove journal [--journal <file>] --json`

Whether a journal file holds an interrupted operation. Always a document, exit 0:

```json
{"version":1,"exists":false}
{"version":1,"exists":true,"kind":"move","disk":4,"disk_guid":"…","part_id":"…",
 "phase":"copy","done":150,"length":300,"total":300,"from":100,"to":200,"chunk":50}
```

- `kind`: `move` | `alloc` | `split` | `merge` — which operation left the journal (a pre-allocate-era move
  journal has no `kind`; readers may treat its absence as `move`).
- `phase` (move only): `hide` | `copy` | `finish`.
- `disk_guid`, `chunk` (**additions** to GUI-SPEC): the disk GUID the journal is bound to
  (resume refuses another disk) and the copy chunk size.
- `total` (**addition**): the bytes the copy sequence covers — `done` counts into it.
  Equals `length` for a full copy and for journals written before NTFS sparse copies
  existed; smaller when the move skipped the volume's free clusters.
- An `alloc` journal instead reports the composite state:

```json
{"version":1,"exists":true,"kind":"alloc","disk":4,"disk_guid":"…","size":32212254720,
 "target_part":"…guid…","donor_part":"…guid…","done_steps":3,"total_steps":6,
 "steps":[{"n":1,"kind":"winre_disable","partition":3},…],
 "inner":{"phase":"copy","done":12345678,"length":1099511627776,"total":9663676416,"chunk":16777216}}
```

  - `size`: the bytes being reallocated. `target_part`/`donor_part` are partition GUIDs.
  - `steps`: the same objects as the `plan` event's `steps[]` below.
  - `inner`: when a crash happened inside a `move` step, the embedded engine journal —
    `phase`, `done`/`total` of the copy sequence (see `total` on the `move` journal
    above), the partition's `length`, `chunk`. Null otherwise.
- A journal file that exists but does not parse reports `{"version":1,"exists":true,
  "error":"…"}` (exit 0 — it is a status query, not a failure).

`resume` reads `kind` itself: a plain `partmove resume` works for every journal kind (`split`/`merge`: see below).

## `partmove move … --json` / `partmove resume … --json`

JSON Lines. A dry run:

```json
{"event":"plan","disk":4,"partition":1,
 "part_id":"301b5364-6226-4141-8e40-212fa57171f4","kind":"basic","type_name":"data",
 "length":31035691008,"from":1048576,"to":17408,"direction":"left","distance":1031168,
 "chunk":515584,"aligned":false,
 "target":{"number":4,"model":"Lexar USB Flash Drive","serial":"54096D265D972205",
   "bus":"USB","size":31037849600,"system":false,"removable":true,"style":"GPT",
   "parts":[{"number":1,"start":1048576,"length":31035691008,"kind":"data","mount":"F:\\"}]}}
{"event":"dry_run"}
```

With `--apply --yes`:

```json
{"event":"plan","disk":4,"partition":1,"…":"…"}
{"event":"warning","message":"target 17408 is not 1 MiB aligned"}
{"event":"progress","phase":"copy","done":515584,"total":30998958080,"rate":26843545}
{"event":"progress","phase":"copy","done":30998958080,"total":30998958080,"rate":31000000}
{"event":"done","start":17408,"seconds":612}
```

- The `plan` event:
  - `direction`: `left` | `right`; `distance` = `|to − from|`; `aligned` = `to` is
    1 MiB-aligned; `kind` (**addition** to GUI-SPEC) is the normalized kind of the
    partition's *current* type GUID (`type_name` for resume is `orig_type`'s name — the
    type it becomes when the move finishes; a partition mid-move reports kind `moving`).
  - `target`: the disk-identity object (`number`, `model`, `serial`, `bus`, `size`,
    `disk_guid`, `system`, `removable`, `style`, `parts[{number,start,length,kind,id,mount}]`).
    The disk GUID and partition IDs are null when unavailable. As of v0.6.6
    the GUI passes this object from the confirmed plan to wipe, restore and
    clone. It needs a serial or GPT GUID. The CLI verifies the identity and
    ranges on the write handle before modifying the target.
  - `partition` is null only in `resume` when the partition cannot be located by id.
  - `checks` (`move --preos` only, #99): the PreOS pre-checks in `allocate`'s check
    shape (`id`/`status`/`name`/`detail`/`fix`/`action`). They are `preos_hibernation`
    (the reserving Windows' hibernation; `fail` with action `hibernate_off` for an
    encrypted C: with hiberfil.sys), `preos_encrypted` (each other BitLocker volume
    checked for a hibernated Windows; also fails when a disk cannot be inventoried) and
    `preos_other_hiber` (each other plain volume's hiberfil.sys: an image or an unreadable
    one fails). A `fail` is followed by an `error` event, and the
    GUI keeps the plan with `blocked`.
- `resume` adds `"resume":true,"phase":"<phase>","done":<bytes>` to `plan`.
- A warning can appear before or after `plan` (e.g. non-MiB-aligned `--to` warns before it).
- `progress`: `phase` is `copy` (the only phase that reports); `done`/`total` are bytes
  actually copied — `total` is the partition `length` for a full copy, less when an NTFS
  bitmap let the move skip free clusters; `rate` is bytes/s.
- `done`: `start` is the partition's new byte offset.
- On failure, an `error` event is the last line and the exit code is nonzero (a simulated
  crash with `--crash-after` exits 99 with no `done`; the journal stays for `resume`).

## `partmove allocate … --json`

`partmove allocate <disk#> --from <part#> --to <part#> --size <n>` makes `size` bytes
of room right after partition `--to` and gives them to it. Existing unallocated gaps
between `--to` and `--from` are used first (each gap floored to a whole MiB, so every
shift stays MiB-aligned); only what the gaps cannot provide comes off the donor.
Each partition between them slides right by its own remaining share — a partition
whose share is 0 does not move and gets no `move` step — and the donor shrinks by its
own share only, so when the gaps cover the request there is no `shrink` step at all
(each move is the same journaled engine as `partmove move`). Shrink/extend are
`Resize-Partition` calls; a moving live-WinRE recovery partition gets
`reagentc /disable` … `/enable` brackets.

JSON Lines. A dry run:

```json
{"event":"plan","disk":4,"from":4,"to":2,"size":32212254720,"free":0,
 "steps":[
   {"n":1,"kind":"winre_disable","partition":3},
   {"n":2,"kind":"shrink","partition":4,"from_length":171798691840,"new_length":139586437120},
   {"n":3,"kind":"move","partition":4,"type":"ebd0a0a2-…","kind_name":"basic",
    "from":172…,"to":204…,"length":139586437120},
   {"n":4,"kind":"move","partition":3,"type":"de94bba4-…","kind_name":"recovery","from":…,"to":…,"length":…},
   {"n":5,"kind":"winre_enable","partition":3},
   {"n":6,"kind":"extend","partition":2,"from_length":…,"new_length":…}],
 "checks":[
   {"id":"size","status":"ok","name":"サイズ","detail":"30720 MiB","fix":"","action":null},
   {"id":"pagefile","status":"fail","name":"ページファイル",
    "detail":"#4 (D:) に Windows のページファイル (pagefile.sys) が設定されています。…",
    "fix":"ページファイルを C: へ移して Windows を再起動してください …",
    "action":{"kind":"pagefile_off","letters":["D:"]}}],
 "moves":[4,3],"max_size":104857600000,
 "target":{"number":4,"model":"Msft Virtual Disk","…":"…"},
 "apply":false}
{"event":"dry_run"}
```

- `plan` event:
  - `from`/`to` are partition **numbers** (`--from`/`--to`), `size` bytes.
  - `free`: bytes of unallocated space inside the (target, donor) span the plan can
    use, every gap floored to a whole MiB. The donor releases
    `size - min(size, free)`; that difference is 0 iff there is no `shrink` step.
  - `steps[]`: the ordered composite steps. `kind` is `winre_disable`, `shrink`, `move`,
    `winre_enable` or `extend`; `partition` the partition number the step acts on
    (numbers are display labels — execution re-resolves by GUID, stored in the journal).
    `shrink`/`extend` steps carry `from_length`/`new_length`; `move` steps carry `type`
    (the partition's real type GUID), `kind_name`, `from`/`to` byte offsets and `length`.
    `shrink` is absent when the gaps cover the request; `to - from` differs per `move`.
  - `checks[]`: every pre-check, worst-first ordering is **not** guaranteed — read them
    all. `status` is `ok` | `warn` | `fail`; `name`/`fix` are Japanese UI strings, and so
    is `detail` (the reason) for every `warn`/`fail` the host checks raise (some `ok`
    details and the pure-geometry checks are still English). A `fail` check means the
    command refuses after `plan` (exit 1, error event); `warn` lets it continue.
    `action` is null or a remedy the GUI can run for the user:
    `{"kind":"pagefile_off","letters":["D:"]}` (run `partmove pagefile --off D: --apply`,
    then restart; not offered when the system drive lacks the room, see below),
    `{"kind":"reboot"}` (the pagefile setting is already changed, the old
    pagefile stays in use until Windows restarts),
    `{"kind":"hibernate_off"}` (run `partmove hibernate --off --apply`: delete
    the running Windows' hiberfil.sys — hibernation **and fast startup** off,
    effective at once) or `{"kind":"shadows_delete","volume":"\\\\?\\Volume{…}"}`
    (run `partmove shadows --delete <volume> --apply`: delete every shadow copy
    stored on that volume — **the restore points are destroyed**). The last two
    appear on the `blocker_*` rows below a failed `shrink` check (the
    online-shrink diagnosis, issue #13 stage A), and `hibernate_off` also on a
    failed `preos_hibernation` check (`--preos` only, see the PreOS section):
    `blocker_pagefile`,
    `blocker_hibernation`, `blocker_shadow` list what immovable thing holds the
    floor (with its size), `blocker_other` warns that nothing known was found
    (the "last unmovable file" is not diagnosed — skipped deliberately), and
    `shrink_offline` is the reserved stage-B note (オフラインでの縮小 — not yet
    implemented). Removing a blocker may raise the online floor; re-run the plan
    to re-measure. `id` values: `size`, `parts`, `donor_fs`, `target_fs`,
    `bitlocker`, `system`, `pagefile`, `pagefile_sys`, `swapfile`, `hibernation`,
    `shrink`, `winre`, `type`, `donor_room`, `blocker_pagefile`,
    `blocker_hibernation`, `blocker_shadow`, `blocker_other`, `shrink_offline`,
    `preos_hibernation` (`--preos` only).
  - `moves`: partition numbers that physically move — only those whose shift is
    nonzero (the donor is absent when the gaps cover the request).
  - `max_size`: how much the request could be — the donor's shrinkable room per
    `Get-PartitionSupportedSize` plus `free`. When the room query fails it is just
    `free` (or null when that is 0 too); a failed query is only a `fail` check
    when the plan would actually shrink the donor.
  - `target`/`apply`/`resume`: as in `move`'s plan event. `resume` adds
    `"resume":true,"done_steps":N`.
  - When no `--apply`, `dry_run` follows as usual.
- `step` events at each step boundary: `{"event":"step","n":N,"of":M,"kind":…,
  "partition":P,"state":"start|done"}`.
- `progress` events inside a `move` step: `{"event":"progress","step":N,"done":…,
  "total":…,"overall_done":…,"overall_total":…,"rate":…}` — `done`/`total` are the
  current move's copied bytes (a sparse NTFS copy's `total` is below its `length`);
  `overall_done`/`overall_total` aggregate all move steps, each estimated at its `length`
  until its real copy total is learned (Windows resize/WinRE steps copy nothing and
  contribute 0).
- `done`: `{"event":"done","seconds":…}`.
- A simulated crash exits 99 with the alloc journal on disk (`kind=alloc` in `journal`);
  `resume` picks it up from the same `--journal` file. A crash with the durable record
  already pointing at the failed step is still resumable.

## `partmove create … --json`

`partmove create <disk#> --size <n> [--offset <o>] [--type data|esp|msr|recovery]
[--fs ntfs|fat32|exfat|none] [--label <l>] [--letter <X>|--no-letter]`: a new GPT
partition in free space, formatted and lettered as asked. JSON Lines. A dry run:

```json
{"event":"plan","op":"create","disk":4,"partition":3,"kind":"basic",
 "type_guid":"ebd0a0a2-b9e5-4433-87c0-68b6b72699c7","type_name":"data",
 "part_id":"a1b2c3d4-…","start":1048576,"length":2147483648,"requested":2000000000,
 "offset_fixed":false,"fs":"ntfs","label":"scratch","letter":"auto",
 "checks":[{"id":"size","status":"ok","name":"サイズ","detail":"2048.0 MiB","fix":"","action":null},…],
 "apply":false,
 "target":{"number":4,"model":"Msft Virtual Disk","…":"…"}}
{"event":"dry_run"}
```

- `op` distinguishes this `plan` event from `move`'s/`allocate`'s: `create` | `delete` |
  `format`.
- `partition`: the GPT slot (1-based) the new partition gets — the lowest free one; null
  when the table is full. `part_id` is the partition GUID minted when the plan was made —
  the exact value an `--apply` writes, shown already in the dry run.
- `start`: byte offset (null when no extent fits). `length` is `--size` rounded up to a
  whole MiB; `requested` is `--size` as given. `offset_fixed`: the extent came from
  `--offset` (then `start` is exactly it) rather than the first free fit.
- `fs` (`ntfs`|`fat32`|`exfat`|`none`), `label` (null when absent), `letter`
  (`"auto"`, `"none"`, or e.g. `"R:"`). `--no-letter` also shows in the entry's GPT
  attributes on disk.
- `checks[]`: same shape as `allocate`'s. `id` values: `size`, `type`, `label`, `letter`,
  `fit`, `slot`. A `fail` refuses after `plan`; `warn` continues (e.g. ESP as NTFS).
- With `--apply`: `plan`, `progress` (`phase:"format"`, `done`/`total` 0–100 percent,
  only when a filesystem is written), then `{"event":"done","seconds":…}`.
  `create` itself is one layout write; there is no journal and nothing to resume — a
  crash may leave the entry without a filesystem or letter, which `format`/drive-letter
  tools can finish.

## `partmove copy <src-disk#> <part#> <dst-disk#> … --json`

`partmove copy <src-disk#> <part#> <dst-disk#> [--offset <o>] [--size <n>]
[--letter <X>] [--no-vss] [--no-verify] [--strict-writers]`: one partition's data
onto free space of another GPT disk. The copy machinery is ssdclone's (a mounted
NTFS source is read from a VSS snapshot, copying the used clusters only; other
sources copy raw). JSON Lines. A dry run:

```json
{"event":"plan","op":"copy","src_disk":0,"src_partition":3,
 "src_part_id":"a1b2c3d4-…","kind":"basic",
 "type_guid":"ebd0a0a2-b9e5-4433-87c0-68b6b72699c7","type_name":"data",
 "src_start":240123904,"src_length":2147483648,
 "disk":4,"partition":2,"part_id":"e5f6a7b8-…","start":1048576,
 "length":2147483648,"requested":null,"offset_fixed":false,"letter":"none",
 "vss":true,"verify":true,
 "method":"NTFS via VSS, allocated clusters","method_kind":"vss",
 "copy_bytes":1073741824,"left_out":["pagefile.sys 1.00 GiB"],
 "checks":[{"id":"commit","status":"ok","name":"コミットの順序","detail":"…","fix":"","action":null},…],
 "apply":false,
 "source":{"number":0,"model":"…","…":"…"},
 "target":{"number":4,"model":"Msft Virtual Disk","…":"…"}}
{"event":"dry_run"}
```

- `op` is `copy`. `src_disk`/`src_partition`/`src_part_id`/`src_start`/`src_length`
  name the source partition; `disk`/`partition`/`part_id`/`start`/`length` the GPT
  slot and extent the copy gets on the target (`partition`/`start` are null when no
  slot/extent is free). `part_id` is freshly minted — never the source's GUID —
  and the entry's type and attributes come from the source (with the no-automount
  bit added unless `--letter`).
- `requested`: `--size` as given (null when absent — then `length` is exactly the
  source's). `--size` smaller than the source fails the `size` check; bigger grows
  the partition and — for an NTFS source — the filesystem, extended after the
  entry is written (`grow` check). `offset_fixed`: the extent came from `--offset`.
- `vss`/`verify` mirror `--no-vss`/`--no-verify`. `method`/`method_kind`/`copy_bytes`
  work like `ssdclone`'s `partitions[]` fields: `method_kind` is `vss` or `raw`,
  and for `vss` the `copy_bytes` are a live-bitmap estimate (the snapshot is only
  taken after confirmation, so the `progress` totals are the real numbers).
  `left_out` lists the files a snapshot does not freeze (same text as the human plan).
- `checks[]`: same shape as `allocate`'s. `id` values: `same_disk`, `sector_size`,
  `moving`, `bitlocker`, `source`, `letter`, `size`, `grow`, `fit`, `slot`,
  `commit`. `commit` is the crash-order note: the GPT entry is written only after
  the copy verifies — a crash earlier leaves unallocated garbage, never a
  half-published partition.
- With `--apply`: `plan`, `vss` (when the source volume is snapshotted), `progress`
  (the ssdclone shape — `partition` is the source partition number; `overall_*`
  equal `done`/`total` here), `partition_done`, then `done`
  (`{"event":"done","op":"copy","seconds":…}`). There is no journal: a crash before
  the entry write leaves free-space garbage a re-run overwrites; a crash after it
  leaves a complete partition (only the NTFS extend may be missing — extend it
  with `Resize-Partition`).

## `partmove backup <disk#> <part#> --to <image-file> … --json`

`partmove backup <disk#> <part#> --to <image-file> [--compress] [--base <earlier-image>]`:
one NTFS partition's used clusters into a `.pmimg` image file (a mounted NTFS is
read through a VSS snapshot — the running C: included — an unmounted one through
its raw $Bitmap). With `--base` the image is a version-2 incremental: only the
fixed-size map blocks whose contents or usage changed against the base's block
map are stored. JSON Lines. A dry run:

```json
{"event":"plan","op":"backup","disk":3,"partition":2,"part_id":"a1b2…",
 "type_name":"data","start":16777216,"length":1572864000,
 "file":"X:\\src.pmimg","compress":false,"est_bytes":20971520,
 "used_bytes":20971520,"method":"NTFS via VSS, allocated clusters",
 "left_out":["pagefile.sys 1.00 GiB"],
 "checks":[{"id":"fs","status":"ok","name":"…","detail":"…","fix":"","action":null},…],
 "apply":false,"base":"X:\\full.pmimg","source":{"number":3,"model":"Msft Virtual Disk","…":"…"}}
{"event":"dry_run"}
```

- `file` is the image path; the run writes `<file>.tmp`, re-reads and verifies
  it, then renames it durably. `est_bytes` is the space-check estimate (header +
  extent table + stored body + the version-2 block maps + SHA-256 trailer);
  `used_bytes` the imaged data total when the bitmap was readable. `base` is
  the `--base` image path, present only for an incremental.
- `method`: `NTFS via VSS, allocated clusters` | `NTFS raw bitmap, allocated
  clusters` | `raw`. `left_out` lists the files a snapshot does not freeze
  (pagefile / swapfile / hiberfil / VSS store) with a ` (zeroed)` marker.
- `checks[]` ids: `fs` (NTFS, not MOVING), `bitlocker`, `out_on_source` (the
  image may not live on the partition it images), `dest_space`, `base`
  (`--base` parses, is an image of this same partition — disk/partition GUIDs,
  length, sector size, NTFS geometry — and is not the output file itself; the
  apply pass re-verifies the base in full before the new link is written).
- With `--apply`: `plan`, `vss` (mounted source only), `progress` (ssdclone
  shape — `done`/`total` are imaged bytes), then `done`
  (`{"event":"done","op":"backup","seconds":…,"bytes":…,"file":…}` — `bytes` is
  the final image file size).

## `partmove restore <image-file> <disk#> … --json`

`partmove restore <image-file> <disk#> [--part <n> | --new] [--size <bytes>]
[--base <image>]`. The image's SHA-256 trailer and extent table are verified in
full before any target byte is written — a corrupt image refuses with the
target untouched. For an incremental image the recorded base names are followed
back to the full root (`--base` overrides only the tip's own link); the whole
chain is verified — every trailer, the id/hash link between members, and the
source geometry match — before the first write, and each used block comes from
the newest member storing it. A dry run:

```json
{"event":"plan","op":"restore","file":"X:\\src.pmimg","compressed":true,
 "incremental":true,
 "image_length":1572864000,"image_bytes":20971520,
 "src_disk_guid":"…","src_part_id":"…","type_name":"data",
 "disk":4,"mode":"new","partition":3,"part_id":"e5f6…","start":1694498816,
 "length":1572864000,"keep_guids":false,"ntfs":true,"grow_fs":false,
 "checks":[{"id":"size","status":"ok","name":"…","detail":"…","fix":"","action":null},…],
 "apply":false,"target":{"number":4,"model":"Msft Virtual Disk","…":"…"}}
{"event":"dry_run"}
```

- `image_length` is the source partition's length recorded in the image;
  `image_bytes` the data it carries. `incremental` is true for a version-2
  incremental tip. `mode` is `new` (a fresh GPT entry in free
  space — `partition` is the slot it gets, `part_id` freshly minted) or `part`
  (`--part`, overwriting the existing partition `partition`; its GPT entry —
  and GUID — stays).
- `keep_guids` mirrors `--keep-guids`; with it the `guid` check refuses when the
  image's disk or partition GUID already exists on an attached disk.
- `grow_fs` is true when an NTFS restore lands in a bigger partition: `--new`
  publishes at `image_length` then `Resize-Partition`s to `length`; `--part`
  writes, then extends the remounted NTFS via `FSCTL_EXTEND_VOLUME`.
- `checks[]` ids include `size` (`--size` smaller than the image, or `--part`
  onto a smaller partition), `fit`/`slot`/`position` (new-partition placement,
  copy's rules), `guid`, `fs` (`--part` onto a non-NTFS when the image carries
  NTFS), `volume`, `commit`, `chain` (an incremental tip's base chain resolves,
  links and matches the source — the count and the oldest member's name are in
  `detail`), plus the delete/format protection rows for
  `--part` (system/ESP/MSR/recovery/pagefile/BitLocker).
- With `--apply`: `plan`, `progress` (restored bytes), then `done`
  (`{"event":"done","op":"restore","seconds":…}`). Same crash story as `copy`:
  a crash before the entry write leaves free-space garbage, never a
  half-published partition.

## `partmove image-info <image-file> [--verify] [--base <image>] --json`

A single document (not events) — read-only, never touches a disk:

```json
{"version":1,"file":"X:\\src.pmimg","image_version":2,"kind":"full",
 "compressed":true,
 "sector_size":512,"bps":512,"cluster":4096,"total_sectors":3072000,
 "disk_guid":"…","part_guid":"…","type_guid":"ebd0a0a2-…","type_name":"data",
 "part_length":1572864000,"data_bytes":20971520,"extents":42,
 "file_len":6503132,
 "chain":[{"file":"X:\\src.pmimg","kind":"full","image_version":2,
   "id":"…","created":1730000000,"block_size":1048576,"num_blocks":1500,
   "used_blocks":20,"…":"…"}],
 "sha256":"…","verified":true,"verify_seconds":1}
```

`sha256`/`verified`/`verify_seconds` appear only with `--verify`, which walks
the whole file — header, extent table, every compressed block chain, and the
trailing SHA-256 — and refuses truncated, overlapping, or tampered images.

`kind` is `full` or `incremental`. `chain[]` lists the members oldest first,
tip last — for a full image it is the single member itself; an incremental
lists every image it restores through, resolved by the recorded base names in
the image's own folder (`--base` overrides the tip's link). Each member carries
the head facts plus, for version 2, `id`/`created`/`block_size`/`num_blocks`/
`used_blocks`, and for an incremental `base_name`/`base_id`/`base_sha256` — the
link `image-info` and `restore` check. `--verify` proves every member and adds
each one's `sha256`; `--base` on a full image, or an unresolvable or mislinked
chain, is an error.

## `partmove schedule … --json`

Scheduled backups (#85). A definition lives in
`%ProgramData%\disk-manage\schedules\<name>.txt` (a `kind=schedule` machine
file); `schedule add` also registers the Task Scheduler task
`\disk-manage\backup-<name>`, which runs `schedule run <name> --apply --yes`
as SYSTEM. `add`/`remove`/`run` emit events like every other applied command;
`list` emits a single document.

`schedule add <disk#> <part#> --dir <folder> --every daily|weekly:<mon,…>
--at HH:MM [--full-every N] [--keep-chains K] [--compress] [--name <id>]`:

```json
{"event":"schedule_plan","op":"schedule","action":"add","name":"d3p2",
 "task":"\\disk-manage\\backup-d3p2","disk_guid":"…","part_guid":"…",
 "dir":"D:\\backups","dest_volume":"\\\\?\\Volume{…}","every":"weekly:mon,fri","at":"03:30",
 "full_every":7,"keep_chains":2,"compress":false,
 "next_run":"2026-11-09 03:30","definition":"C:\\ProgramData\\disk-manage\\schedules\\d3p2.txt",
 "checks":[{"id":"exe","status":"ok",…}],"apply":false}
```

The `exe` check fails when the running `partmove.exe` is not the installed one
under `%ProgramW6432%` — a task must never run a user-writable binary as
SYSTEM. `name` and `task` checks fail on a conflict. `dir-acl` warns when the
destination volume cannot persist ACLs (FAT/exFAT): the scheduled images then
get no SYSTEM/Administrators-only DACL and anyone who can open the drive can
read, replace or delete them. It fails when the volume cannot be identified
(a share, a subst drive), since `run` could not use it either. `dest_volume`
is the `\\?\Volume{GUID}` of the destination's drive root, which the
definition records ("" in a plan whose `dir-acl` failed). A drive letter can
come to name another volume; a volume GUID cannot. `dir` is the
destination chain. SYSTEM writes images there and deletes retired chains, so
the folder and every folder above it, up to the drive root, must be plain
folders (no junction, no mounted folder) that only SYSTEM/Administrators can
change; otherwise a user could rename one and swap a junction in. A folder
that does not exist yet passes when its parent chain does, and `--apply`
creates it. An existing folder passes only when it already meets the rule
itself, because `add` never re-DACLs an existing folder. `dir` fails when
neither the folder nor its parent exists. `fs`/`moving`/`bitlocker`/`dest` are
`backup`'s own source checks (same ids, see `backup`), so a schedule every
run would refuse — non-NTFS, mid-move, BitLocker, `--dir` on the source
itself — fails at `add`; destination space is judged per run, not here.
`--apply` secures `%ProgramData%\disk-manage`, `schedules` and `logs` with
the protected DACL (a missing directory is created with it; an existing one
is re-owned through a handle that never follows a reparse point), brings an
existing `logs\partmove.log` to the same owner/DACL, creates a new
destination folder born with the protected DACL (failing if one appeared in
the meantime) and re-proves the destination chain, writes the definition
via CREATE_NEW `.tmp` + durable rename — every file is born with an explicit
owner-Administrators, SYSTEM/Administrators-only descriptor, whatever the
host's default-owner policy — verifies the definition's and the task XML's
ACL before registering, and registers the task; a `done` event follows.
Before the definition it writes the destination key `<dir>\<name>.dest-key`:
32 bytes from the system CSPRNG, CREATE_NEW under the same descriptor (a
leftover from an earlier add is replaced). The definition records its
SHA-256 as `dest_key`, which no JSON document carries.

`schedule list`:

```json
{"version":1,"schedules":[
  {"name":"d3p2","disk_guid":"…","part_guid":"…","dir":"D:\\backups",
   "dest_volume":"\\\\?\\Volume{…}","every":"daily","at":"03:30","full_every":7,"keep_chains":2,
   "compress":false,"created":1730000000,"task":true,
   "next_run":"2026-11-05 03:30","valid":true,
   "last":{"state":"ok","ended":1730000000,"backup":"full",
           "file":"d3p2-20261104-003056-full.pmimg","error":""}},
  {"name":"old","valid":false,"error":"bad schedule definition: …"}]}
```

`task` is the `/Query /XML` existence check (the locale-dependent CSV listing
is never parsed); `next_run` is computed from the definition, not read from
the scheduler. `last` is the parsed `<name>.last.txt` record (`kind=sched-last`)
— absent when the schedule never ran or the record is unreadable; `error` is
non-empty when `state` is `error`.

`schedule run <name>`:

```json
{"event":"schedule_decision","op":"schedule","action":"full","name":"d3p2",
 "base":null,"output":"D:\\backups\\d3p2-20261104-003056-full.pmimg",
 "chains":1,"keep_chains":2,"delete":["d3p2-20261001-030000-full.pmimg"],"apply":false}
```

`action` is `full` or `incr` (or `remove` for `schedule remove`). `base` is
the incremental's base — the tip of the newest structurally complete chain;
`delete` lists the files retention would remove (only ever non-empty for a
full, since retention fires only after a new full verifies and publishes).
`run` checks the whole trust chain — `%ProgramData%\disk-manage`, `schedules`,
the run-log directory, the run log itself and the definition file: none may be
a reparse point, and for each the owner must be SYSTEM or Administrators and
no ACE may grant write-capable rights to any other SID (any ACE type other
than allow/deny is refused outright); the run log must also have exactly one
link — all before the definition is opened. Before anything in the
destination is read or deleted, it requires the drive to still hold
`dest_volume`. A user who can plug in a stick could otherwise give it the
letter while the real volume is away: on FAT there is no ACL to check, and
on NTFS they can build a folder just like `add`'s. On a mismatch the run
fails, writing nothing there, and the schedule must be removed and added
again. Then it re-proves `add`'s destination chain, on handles opened
without following a reparse point, and requires the destination key to be a
plain 32-byte file that passes the trust rule (on an ACL volume) and hashes to
`dest_key`. The volume GUID is no secret: `mountvol` lists it, and a byte
copy of the volume, or a stick made with its partition GUID, comes up under
the same one. The key cannot be read off the host without admin rights.
Without it, or with another key, the run fails the same way. The snapshot
and an incremental's hash pass can take minutes after these checks, so on
`--apply` the image's `.tmp` is checked again as soon as it is created,
before its first byte: the volume its handle is on, the volume the drive
letter names and the key must all still match. Otherwise the `.tmp` is
deleted and the run fails. In the destination only
files whose owner and DACL pass the same rule count as candidates, so an
image someone else could write is never a base and never deleted. It
resolves the source by its disk/partition GUIDs (exactly one must match), and
on `--apply` writes
`schedules\<name>.last.txt` (`kind=sched-last`) with `state`/`started`/
`ended`/`backup`/`file` (the image's file name, no directory)/`bytes`/
`deleted`/`error` — unless `%ProgramData%\disk-manage` or `schedules` has
become a reparse point, in which case nothing is written there.

`schedule remove <name>` emits the same `schedule_decision` shape with
`"action":"remove"`; `--apply` deletes the task and the definition — never an
image file.

## `partmove split …` / `partmove merge … --json`

`partmove split <disk#> <part#> --dir <folder> [--dir …] [--label L] [--letter X | --no-letter]`
shrinks the partition, creates a new NTFS partition in its tail and moves the folders
there. `partmove merge <disk#> <A#> <B#>` moves all of B (minus System Volume Information
and $RECYCLE.BIN) into `A:\_merged_<B's label>`, deletes B and extends A over it. Files
move one by one: copy to `<name>.dm-partial`, SHA-256 compare, rename, delete the source.

JSON Lines. A dry run:

```json
{"event":"plan","op":"split","disk":4,
 "steps":[
   {"n":1,"kind":"resize","partition":2,"part_id":"…","new_length":1717567488},
   {"n":2,"kind":"create","partition":null,"part_id":"…","start":…,"length":…,"label":"Photos","letter":"F:"},
   {"n":3,"kind":"move","partition":2,"part_id":"…","src":"Photos","to_partition":null,"to_part_id":"…","dst":"Photos"}],
 "checks":[{"id":"fs","status":"ok","name":"ファイルシステム","detail":"#2: NTFS","fix":"","action":null},…],
 "files":131,"bytes":52428800,
 "problems":[{"path":"\\\\?\\Volume{…}\\Photos\\a.jpg","why":"in use"}],
 "target":{"number":4,"…":"…"},"apply":false}
{"event":"dry_run"}
```

- `steps[].kind`: `resize` | `create` | `move` | `delete`. Partitions are bound by GUID
  (`part_id`); `partition`/`to_partition` is the current number, `null` for the new
  partition before it exists or a deleted one. In a merge `src` is `""` (the volume root).
- `files`/`bytes`: what the moves carry. `problems`: files the scan refuses (in use, EFS,
  hard links, unsupported reparse points such as cloud placeholders); any problem is a
  `files` check with status `fail`.
- With `--apply` (needs `--yes`), per step `{"event":"step","n":N,"of":M,"kind":…,"state":"start"}`,
  during a move `{"event":"progress","step":N,"files":…,"files_total":…,"done":…,"total":…,"rate":…}`
  (bytes in `done`/`total`, bytes/s in `rate`), and finally `{"event":"done","seconds":…}`.
- The journal is `kind=split|merge`; `partmove journal --json` reports
  `{"exists":true,"kind":"split","disk":…,"disk_guid":…,"done_steps":…,"total_steps":…,"steps":[…]}`
  and `partmove resume` continues it (its plan event carries `"resume":true,"done_steps":N`).

## `partmove recluster <disk#> <part#> --cluster <bytes> --stage <X:\dir> … --json`

Changes an NTFS volume's cluster size without losing its files: `stage` moves
the whole volume into the `--stage` folder on another NTFS volume (fmove rules:
`.dm-partial` → SHA-256 → rename → delete), `format` reformats the volume at
the new cluster size — same GPT entry, same label and drive letters — and
`restore` moves everything back and removes the stage folder. The format step
runs only after the stage folder re-verifies against the file/byte tally the
journal recorded, so a crash leaves every file whole on at least one side.

JSON Lines. A dry run:

```json
{"event":"plan","op":"recluster","disk":4,"partition":2,
 "stage":"E:\\dm-stage","cluster_from":4096,"cluster_to":65536,
 "steps":[
   {"n":1,"kind":"stage","partition":2,"part_id":"…"},
   {"n":2,"kind":"format","partition":2,"part_id":"…","cluster":65536,"label":"Data"},
   {"n":3,"kind":"restore","partition":2,"part_id":"…"}],
 "checks":[{"id":"fs","status":"ok","name":"ファイルシステム","detail":"#2: NTFS","fix":"","action":null},…],
 "files":131,"bytes":52428800,
 "problems":[{"path":"\\\\?\\Volume{…}\\a.dat","why":"in use"}],
 "target":{"number":4,"…":"…"},"apply":false}
{"event":"dry_run"}
```

- `steps[].kind`: `stage` | `format` | `restore` (only `format` carries
  `cluster`/`label`). `cluster_from` is the boot sector's current bytes/cluster,
  null when unreadable (the `cluster` check then fails).
- `checks[]`: the `delete`/`format` protection matrix (`windows`, `boot_esp`,
  `moving`, `esp`, `msr`, `recovery`, `bitlocker`, `pagefile`, `volume`) plus
  recluster-specific ids: `fs` (NTFS only), `cluster` (fail for a non
  power-of-two outside 512 B–64 KiB, the same size as now, or an unreadable
  boot sector), `stage`/`stage_fs` (the folder must live on a different NTFS
  volume), `space` (its free space vs the move set's estimate), `files` (any
  `problems` entry fails it).
- With `--apply` (needs `--yes`): per step
  `{"event":"step","n":N,"of":M,"kind":…,"state":"start"}`, during the file
  moves `{"event":"progress","step":N,"files":…,"files_total":…,"done":…,"total":…,"rate":…}`,
  then `{"event":"done","seconds":…}`.
- The journal is `kind=recluster`; `partmove journal --json` adds `stage`,
  `moved_files`/`moved_bytes` (the tally the format step re-verifies), and
  `partmove resume` continues it (plan carries `"resume":true,"done_steps":N`).

## `partmove delete <disk#> <part#> --json`

Removes the GPT entry (a mounted volume is locked + dismounted first). JSON Lines:

```json
{"event":"plan","op":"delete","disk":4,"partition":3,"part_id":"a1b2c3d4-…",
 "kind":"basic","type_name":"data","start":1048576,"length":2147483648,
 "checks":[{"id":"volume","status":"ok","name":"ボリューム",
   "detail":"マウント中のボリュームをロックして dismount します","fix":"","action":null}],
 "apply":false,"target":{…}}
{"event":"dry_run"}
```

- `checks[]` are the protection checks; `id` values: `windows` (the partition holds the
  running Windows — never deleted), `boot_esp` (the ESP this Windows booted from — never),
  `moving` (a torn partmove move — never), `esp`, `msr`, `recovery`, `bitlocker`,
  `pagefile` (all refused unless `--force-system`, then `warn`), `volume` (`ok` when the
  run will dismount a mounted volume), `flags` (Get-Partition unreadable — fails closed).
- With `--apply --yes`: `plan`, then `{"event":"done","seconds":…}`.

## `partmove format <disk#> <part#> --json`

`partmove format <disk#> <part#> --fs ntfs|fat32|exfat [--label <l>] [--full]
[--force-system]`: rewrites the filesystem on the partition's volume with FMIFS
`FormatEx` (quick unless `--full`). The partition itself (offset, length, GUIDs) is
untouched. Same protection checks as `delete` plus `volume` — `fail` when the partition
has no volume to format (e.g. an MSR).

```json
{"event":"plan","op":"format","disk":4,"partition":3,"part_id":"a1b2c3d4-…",
 "kind":"basic","start":1048576,"length":2147483648,"fs":"exfat","label":null,
 "quick":true,"checks":[…],"apply":false,"target":{…}}
{"event":"dry_run"}
```

With `--apply`: `plan`, `progress` (`phase:"format"`, percent), `done`.

## `partmove wipe <disk#> [<part#>] [--trim] [--verify] --json`

Use a positional partition number. Omitting it selects the entire disk.
Unsupported options such as `--part` and `--size` are rejected before opening the device.

Zero-fills one partition's byte range (its GPT entry stays) or, without `<part#>`,
the whole disk including the partition table. A partition wipe shares `delete`'s
protection checks; a whole-disk wipe always fails on the disk that runs Windows —
no flag downgrades that — and locks + dismounts every mounted volume first, like
`delete`. JSON Lines. A partition dry run:

```json
{"event":"plan","op":"wipe","disk":4,"partition":3,
 "part_id":"a1b2c3d4-…","kind":"basic","type_name":"data",
 "start":1048576,"length":2147483648,"verify":true,"trim":false,
 "checks":[{"id":"volume","status":"ok","name":"ボリューム",
   "detail":"マウント中のボリュームをロックして dismount します","fix":"","action":null}],
 "apply":false,"target":{…}}
{"event":"dry_run"}
```

- `op` is `wipe`. `partition`/`part_id`/`kind`/`type_name` appear only on a
  partition wipe; a whole-disk plan has none of them — `start` is 0 and `length`
  the disk's full size.
- `verify`/`trim` mirror the flags.
- `checks[]`: same shape as `allocate`'s. A partition wipe carries `delete`'s ids
  (`windows`, `boot_esp`, `moving`, `esp`, `msr`, `recovery`, `bitlocker`,
  `pagefile`, `volume`, `flags`). A whole-disk wipe instead carries `windows`
  (the disk runs Windows — `fail`; no flag downgrades it), `volume` (`ok` while
  volumes will be locked + dismounted — a volume that cannot be locked fails the
  apply), `pagefile` and `bitlocker` (both `warn` under `--force-system`).
- With `--apply --yes`: `plan`, `progress` events `phase:"wipe"` (`done`/`total`
  bytes zeroed, `rate`), then `phase:"verify"` when `--verify` reads the range
  back, then `{"event":"done","op":"wipe","seconds":…,"verified":…,"trim":…}`.
  `trim` is null without `--trim`, else `"done"` | `"unsupported"` | `"failed"`;
  an unsupported or failed TRIM never fails the wipe and a failure also sends a
  `warning`.
- The volumes overlapping the range are locked + dismounted for the whole
  write/verify/trim. There is no journal and nothing to resume: a wipe is
  idempotent, and a crash mid-wipe leaves the partition table valid (a partition
  wipe writes only inside its range; a whole-disk wipe writes front to back, so
  the table is already gone before partition data is).

## `partmove recover <disk#> [--deep] [--apply --pick <n>] --json`

Scans the disk's unallocated space — never inside existing partitions — for
deleted NTFS/FAT32/exFAT volumes and reports candidates with a confidence.
Read-only without `--apply`; `--pick` writes one candidate back as a basic-data
GPT entry with a fresh unique GUID (through the same path `create` uses).
JSON Lines:

```json
{"event":"progress","phase":"scan","done":1048576,"total":3145728000,"rate":268435456}
{"event":"candidates","disk":4,"deep":false,"scanned":3145728000,
 "candidates":[{"n":1,"fs":"ntfs","start":17825792,"length":734003200,
   "label":"DATA","via_backup":false,"confidence":"high",
   "notes":["backup boot sector","$MFT","$MFTMirr"]}]}
{"event":"dry_run"}
```

- `progress` phase `scan`: `done`/`total` are bytes of unallocated space covered;
  the fast pass tests 1 MiB-aligned offsets only, so `done` moves in MiB steps
  (the every-sector `--deep` pass moves in read blocks).
- `candidates` is emitted once per scan. Each candidate: `n` (the `--pick`
  number), `fs` (`ntfs` | `fat32` | `exfat`), `start`/`length` (the byte range a
  restore would give it — NTFS's includes the volume's last-sector boot-sector
  copy), `label` (null when unreadable), `via_backup` (the hit was a backup boot
  sector and the volume's real start was derived from it), `confidence` (`high`
  when every check the filesystem offers passed — the other boot-sector copy
  matching, and for NTFS the $MFT/$MFTMirr record signatures — else `low`),
  `notes` (the deeper checks that passed).
- Without `--apply`, `dry_run` closes the stream; the scan never writes.
- With `--apply --pick <n>`: `plan` (`op:"recover"`, `pick`, `candidate` — the
  same shape as above, `partition` — the GPT slot it gets, null when the table
  is full — `kind:"basic"`, the minted `part_id`, `checks`, `apply`, `target`),
  then `{"event":"done","op":"recover","seconds":…}`. `checks[]` ids: `fit`
  (the range inside the usable area and sector-aligned — `fail`), `overlap` (an
  existing partition in the way — `fail`), `slot` (a free GPT entry — `fail`).
  Overlaps are always refused.

## `partmove check <disk#> <part#> [--surface] [--repair] [--allow-system-disk] [--apply --yes] --json`

Runs `chkdsk` on the partition's volume — read-only (no `/f`) by default — or,
with `--surface`, reads the partition's whole byte range from the raw disk and
reports the unreadable runs. `--surface` and `--repair` are exclusive;
`--repair` runs `chkdsk /f /x` and needs `--apply --yes` (and, in `--json`,
`--yes` like every apply). The process exit code mirrors chkdsk's:
0 = clean, 1 = repaired, 2 = needs cleanup, 3 = errors or the check could not
run. JSON Lines. A dry run:

```json
{"event":"plan","op":"check","disk":4,"partition":3,
 "part_id":"a1b2c3d4-…","kind":"basic","type_name":"data",
 "start":1048576,"length":2147483648,"volume":"E:\\","fs":"NTFS",
 "surface":false,"repair":false,
 "checks":[{"id":"fs","status":"ok","name":"ファイルシステム","detail":"#3: NTFS","fix":"","action":null}],
 "apply":false,"target":{…}}
{"event":"check","repair":false,"target":"E:","code":0,"verdict":"clean",
 "summary":["…","…"]}
```

- `op` is `check`. `volume` is what chkdsk will be invoked on — the first drive
  letter when the volume has one, else its `\\?\Volume{…}\` path (the plan shows
  the volume's identity; chkdsk itself only accepts a letter or mount point,
  so a letterless volume is refused by the `fs` check).
- `fs`: the volume's filesystem name, null when no volume covers the partition.
- `checks[]`: same shape as `allocate`'s. `id` values: `part` (exists — `fail`),
  `fs` (`ok` only for a mounted NTFS volume: no covering volume, a non-NTFS
  filesystem, and an NTFS volume with no drive letter are all `fail` — chkdsk
  needs a letter to open it), `bitlocker` (the `-FVE-FS-` signature plus, when
  encrypted, `manage-bde`'s protection state — `ok` for an unlocked or
  plaintext volume, `fail` when locked or mid-conversion, `fail` closed when
  the first sector cannot be read), `windows` (the partition the running
  Windows lives on — `fail` for `--repair`, `warn` for a read-only check,
  always `fail` when it cannot be identified).
- A `fail` check sends an `error` event after the plan — nothing is run.
- Without `--surface`: `{"event":"check","repair":<bool>,"target":"<volume>",
  "code":<0-3>,"verdict":"clean|repaired|cleanup|errors","summary":[…]}`.
  `summary` is chkdsk's output shrunk to its section headings and its final
  report lines; `code` 4+ maps to `errors`.
- With `--surface`: `progress` events `phase:"surface"` (`done`/`total` bytes,
  `rate`), then `{"event":"surface","scanned":…,"bad_count":…,
  "bad":[{"offset":…,"length":…},…]}` — `offset`/`length` are byte positions
  inside the partition's start (not the disk's) of each unreadable run, merged
  from the 1 MiB read blocks. Nothing is written and no volume is touched, so
  the `fs`/`bitlocker` checks do not apply (the plan still shows what was
  found); `windows` still does — reading raw sectors under the live system
  partition's range is legal but the refusal rule stands for `--repair` only,
  and a read-only surface scan keeps it a `warn`.
- `--repair` writes (chkdsk /f locks + dismounts the volume); it is gated by
  `--apply --yes`, the confirmation gate, and the run log like every apply.
  Exit code is the verdict (0/1/2/3), not the apply success/failure split —
  an `error` event or a refused plan still exits 1.

## `partmove ntfs-map <disk#> <part#> --json`

Walks the partition's whole NTFS straight off the raw sectors: every in-use
MFT record and every attribute run, checked against `$Bitmap`, plus the
volume's health (#13, the ground the offline shrink builds on). Read-only.
`--apply` is refused. The volume is locked and dismounted while the walk
reads, and Windows remounts it on the next access. If the lock is refused
because files are open, the command fails and the volume stays as it was.
JSON Lines:

```json
{"event":"plan","op":"ntfs-map","disk":4,"partition":2,
 "part_id":"a1b2c3d4-…","kind":"basic","type_name":"data",
 "start":17825792,"length":2147483648,
 "checks":[{"id":"part","status":"ok",…},{"id":"fs","status":"ok",…},{"id":"windows","status":"ok",…}],
 "apply":false,"target":{…}}
{"event":"ntfs_map","cluster_size":4096,"clusters":524031,"record_size":1024,
 "mft_records":4352,"records":4210,"extension_records":3,"segments":2050,
 "runs":3911,"sparse_runs":12,"owned":398112,"high":523990,
 "volume":{"major":3,"minor":1,"flags":0},"hiberfil":null,
 "problems":[],"health":[],"code":0,"verdict":"clean"}
```

- `checks[]` `id` values:
  - `part`: the partition exists and is not MOVING.
  - `fs`: `ok` only for a plaintext NTFS boot sector the walk can read. It
    must state the disk's sector size, and its clusters must fit the
    partition. `fail` for BitLocker, because the sectors are ciphertext,
    for any other filesystem, and when the first sector cannot be read.
  - `windows`: always `fail` for the running Windows' partition, whose
    volume can never be locked, and when that partition cannot be
    identified.

  A `fail` sends an `error` event and nothing is locked.
- `ntfs_map` fields:
  - `owned`: the clusters that hold attribute data.
  - `high`: one past the highest of them.
  - `records`: in-use base and extension records. `extension_records` is
    the extension records among them.
  - `segments`: non-resident attribute segments.
  - `runs`: their runs that hold clusters. `sparse_runs` counts the others.
  - `volume`: `$VOLUME_INFORMATION`, or null when it is missing.
  - `hiberfil`: the first 4 bytes of `\hiberfil.sys` as ASCII (`.` for
    anything else), or null when there is none.
- `problems`: every inconsistency, at most 50:
  - a run shared by two attributes;
  - `$Bitmap` bits no run explains, or runs on clusters `$Bitmap` calls free;
  - `$MFT:$BITMAP` against the records' in-use flags;
  - an attribute's segments not tiling its VCNs, or sizes that do not fit;
  - attribute lists and extension records that do not point at each other.
- `health`: what keeps the volume from being quiescent:
  - pending `$Volume` work (dirty, log resize, upgrade, repair);
  - an NTFS version other than 3.1;
  - a `$LogFile` that was not closed cleanly;
  - a hibernation image in `hiberfil.sys` (the same signatures PreOS
    refuses).
- `code` / `verdict`, which is also the process exit code:
  - `0` `clean`;
  - `2` `not_quiescent`: the map is consistent but `health` is not empty;
  - `3` `inconsistent`: `problems` is not empty.

  A walk that meets a structure it does not fully understand fails with an
  `error` event and exits 1, so the map never guesses.

## `partmove fsconvert <disk#> <part#> --to ntfs [--force-system] [--apply --yes] --json`

Converts a FAT/FAT32 partition's volume to NTFS in place with Windows' own
`convert <X>: /fs:ntfs /x` — the drive letter is required, `/x` force-dismounts
the volume, and the current label is answered to its stdin prompt. One-way:
NTFS never converts back to FAT32 (a later stage may add the
copy-onto-another-partition route). JSON Lines. A dry run:

```json
{"event":"plan","op":"fsconvert","disk":4,"partition":3,
 "part_id":"a1b2c3d4-…","kind":"basic","type_name":"data",
 "start":1048576,"length":2147483648,"volume":"E:\\","fs":"FAT32","to":"ntfs",
 "used_bytes":1073741824,"free_bytes":1073741824,"need_bytes":52428800,
 "checks":[{"id":"fs","status":"ok","name":"ファイルシステム","detail":"#3: FAT32","fix":"","action":null}],
 "apply":false,"target":{…}}
{"event":"dry_run"}
```

- `op` is `fsconvert`. `volume` is the letter convert runs on (null when the
  volume has none — the `letter` check then fails). `fs` is the source
  filesystem name, null when no volume covers the partition.
- `used_bytes`/`free_bytes`/`need_bytes`: the volume's figures and the
  estimate convert's NTFS metadata takes (~1% of used, 50 MiB floor) — all
  null when the space could not be measured (the `space` check only warns
  then; convert re-measures and refuses on its own).
- `checks[]`: same shape as `allocate`'s. Partition protections come from
  `delete`/`format`'s matrix (`windows`, `boot_esp`, `moving`, `esp`, `msr`,
  `recovery`, `bitlocker`, `pagefile`, `volume` — `--force-system` degrades the
  flag-checkable ones). `fsconvert`-specific ids: `fs` (`ok` only for FAT or
  FAT32 — NTFS fails "already NTFS", exFAT/ReFS/no-volume fail "unsupported"),
  `letter` (a drive letter for convert to open — `fail` when letterless, the
  fix names `partmove letter`), `space` (`fail` under the estimate), `dirty`
  (`warn` when the volume's dirty flag is set — `partmove check --repair`
  first — or unreadable).
- A `fail` check sends an `error` event after the plan — nothing is run.
- Without `--apply`, `dry_run` closes the stream.
- With `--apply --yes`: `plan`, `progress` `phase:"convert"` (`done`/`total`
  are 0 — convert reports no progress, the event only marks the run started),
  then `{"event":"fsconvert","target":"<letter>","code":0,"fs":"NTFS",
  "seconds":…,"summary":[…]}` — `fs` read back after the run — then `done`.
  A nonzero `code` or a read-back that is not NTFS is an `error` event, exit 1.

## `partmove fsconvert <disk#> <part#> --to fat32 --stage <X:\dir> [--accept-loss] [--apply --yes] --json`

NTFS -> FAT32 has no in-place converter: every file moves to a verified stage
folder on another NTFS volume (`.dm-partial` copy → SHA-256 → rename → the
source goes), the volume is quick-formatted FAT32 by FormatEx — the GPT
entry, label and drive letters stay — and the contents move back. FAT32
cannot hold what NTFS can: the pre-scan lists every loss and the journal's
drop set records what the run drops. JSON Lines. A dry run:

```json
{"event":"plan","op":"fsconvert","to":"fat32","disk":4,"partition":3,
 "stage":"Q:\\stg",
 "steps":[{"n":1,"kind":"stage","partition":3,"part_id":"a1b2…"},
          {"n":2,"kind":"format","partition":3,"part_id":"a1b2…","fs":"FAT32","label":"DATA"},
          {"n":3,"kind":"restore","partition":3,"part_id":"a1b2…"}],
 "checks":[{"id":"fs","status":"ok","name":"File system","detail":"#3: NTFS","fix":"","action":null}],
 "files":12,"bytes":4194304,
 "losses":[{"path":"junc","kind":"junction/symlink"},{"path":"data\\f0.bin","kind":"alternate streams"}],
 "problems":[],
 "accept_loss":true,
 "apply":false,"target":{…}}
{"event":"dry_run"}
```

- `op` is `fsconvert`, `to` is `fat32`. The three steps mirror `recluster`'s:
  `stage` → `format` (`fs:"FAT32"`, `label`) → `restore`.
- `losses[]`: `{path, kind}` for every entry the FAT32 target cannot carry —
  `alternate streams`, `non-default ACL`, `hard link`, `junction/symlink`,
  `EFS-encrypted`, `compressed`, `sparse`, `name FAT cannot hold`,
  `path too long`, `over 4 GiB`.
- `problems[]`: `{path, why}` — the fatal move problems (open files,
  unsupported reparse points).
- `accept_loss` echoes the flag: without it, any `losses` entry fails the
  `losses` check (`fail`); with it, the check is `warn`. `over 4 GiB` entries
  fail the separate `big` check even with `--accept-loss`.
- `checks[]`: the `recluster` matrix plus `size` (`fail` over 32 GiB —
  FormatEx cannot build a bigger FAT32 — or under the ~32 MiB / 65525-cluster
  floor) and `big`. Partition protections come from `partops` `FsConvert`.
- With `--apply`: `step`/`progress` events like `recluster`'s, then `done`.
- The journal is `kind=fsconvert`; `partmove journal --json` adds `stage`,
  `moved_files`/`moved_bytes`, `drops` (lowercase rels the stage skips), and
  the step array. `resume` on it emits the same `plan` with `resume:true` and
  `done_steps`.
- A crash between any two steps resumes correctly — the format re-tallies the
  stage against the journal's `moved` count and refuses to format if they
  disagree.

## `partmove resize <disk#> <part#> (--size <n> | --by <+n|-n>) --json`

Shrinks or extends one NTFS partition in place — a single `Resize-Partition`,
the same op `allocate`'s `shrink`/`extend` steps use, so the filesystem and the
GPT entry change together. An extend only reaches into the free space directly
after the partition (to grow it by taking space from a later partition, use
`allocate`). `new_length` must be a whole number of MiB. JSON Lines. A dry run:

```json
{"event":"plan","op":"resize","disk":4,"partition":3,"part_id":"a1b2c3d4-…",
 "kind":"basic","type_name":"data","start":1048576,"length":1468006400,
 "direction":"shrink","new_length":838860800,"min_length":314572800,
 "max_length":1468006400,"free_after":0,
 "checks":[{"id":"size","status":"ok","name":"サイズ","detail":"800.0 MiB","fix":"","action":null},…],
 "apply":false,"target":{…}}
{"event":"dry_run"}
```

- `direction`: `shrink` | `extend`; null when the request changes nothing (the
  `size` check fails with "already that size").
- `length`: the current partition length; `new_length`: the requested one
  (`--size` as given, or `length` + `--by`).
- `min_length`: `Get-PartitionSupportedSize`'s `SizeMin` — the shrink floor set
  by immovable files; null when the query was not made or failed (a non-NTFS
  partition has no answer). It is queried for any NTFS partition, so `--by 0`
  (a failing `size` check, nothing else changes) is a read-only bounds probe.
- `max_length`: the effective extend ceiling — `length` plus `free_after` (the
  free bytes directly after the partition, up to the next partition's start or
  the usable end), tightened further when `Get-PartitionSupportedSize` reports a
  lower `SizeMax`. `free_after` is always the geometric gap, whatever the
  direction.
- `checks[]`: same shape as `allocate`'s. `id` values: `size` (MiB alignment or
  a no-change request), `part` (exists; basic-data or recovery type — ESP, MSR
  and MOVING refuse), `room` (extend only: fits the free space after), `fs`
  (the volume is NTFS), `bitlocker` (the FVE signature: `ok` for an unlocked, settled volume, which Windows
  resizes encrypted; locked or mid-conversion `fail`s, `warn` under `--force-system`;
  `fail` when the first sector cannot be read), `shrink`
  (shrink only: `new_length` ≥ `SizeMin`; `fail` when the floor cannot be read),
  `extend` (extend only: `new_length` ≤ `SizeMax`; `warn` when the query itself
  failed — the geometric `max_length` still stands), `hibernation` (shrink
  only: a live hibernation image on the volume fails closed, like `allocate`),
  and — after a failed `shrink` — the same online-shrink blocker diagnosis as
  `allocate`: `blocker_pagefile`, `blocker_hibernation`, `blocker_shadow`,
  `blocker_other`, `shrink_offline` (see `allocate`; `hibernate_off` and
  `shadows_delete` actions are offered there too).
- With `--apply --yes`: `plan`, then `{"event":"done","seconds":…}` — one
  `Resize-Partition`, so no journal and nothing to resume. A retried `--apply`
  that finds the partition already at `new_length` is a no-op success; the
  partition's length is read back and verified after the call.

## `partmove pagefile [--off <drive>]… [--apply] --json`

Where the running Windows keeps its pagefiles, and with `--off` the change that takes them
off those drives: the PagingFiles registry value loses every entry on an `--off` drive,
and when none is left a system-managed `<system drive>pagefile.sys 0 0` is added. The
system drive itself cannot be `--off`. Windows applies the value at the next boot. An
`--off` drive with no configured pagefile is an error (nothing to change). `--apply` needs
`--yes` in `--json` mode (the GUI confirms) and is logged to the run log like every
`--apply`; it writes no disk. `--apply` is refused (nothing written) when the system drive
would get a new pagefile and its free space is below `system_need` + 2 GiB.

```json
{"version":1,"system":"C:","active":["D:\\pagefile.sys"],
 "configured":["D:\\pagefile.sys 0 0"],"after":["C:\\pagefile.sys 0 0"],
 "system_need":11811160064,"system_free":32242831360,
 "applied":true,"reboot_required":true}
```

- `active`: Win32_PageFileUsage paths (in use now); `configured`: PagingFiles before the
  change; `after`: PagingFiles after `--off` (= `configured` without `--off`).
- `system_need`: bytes the system drive takes on — the allocated size of the pagefiles in
  use on the `--off` drives, when `after` gives the system drive a pagefile it did not
  have (0 otherwise, and 0 without `--off`). `system_free`: its free bytes; null without
  `--off`.
- `applied`: the value was written (and read back equal).
- `reboot_required`: a pagefile in use is on a drive the (new) configuration no longer
  names.
- Errors are an error document (`{"version":1,"error":…}`), exit 1.

## `partmove hibernate [--off] [--apply] --json`

The running Windows' hiberfil.sys. Without `--off` this is a read-only listing;
with `--off --apply` it deletes the file through the documented
`CallNtPowerInformation(SystemReserveHiberFile)` call (hibernation and fast
startup off, effective at once — no reboot), not a `powercfg /h off` shell-out:
no child process, no parsing, and it is exactly the operation the OS exposes
for this. `--apply` needs `--yes` in `--json` mode and is logged like every
`--apply`; `--off` on a system without hiberfil.sys is an error (nothing to
change). After `--apply` the file's absence is verified.

```json
{"version":1,"system":"C:","path":"C:\\hiberfil.sys","exists":true,
 "size":8574435328,"applied":true}
```

- `system`: the running Windows' drive; `path`: the hiberfil.sys it governs.
- `exists`/`size`: before any change (`size` null when unreadable).
- `applied`: `hibernate --off --apply` ran (hiberfil.sys verified gone).
- Errors are an error document (`{"version":1,"error":…}`), exit 1.

## `partmove shadows [--delete <volume>]… [--apply] --json`

System Restore's shadow storage per volume — the VSS diff areas physically
hosted on it — through the VSS management COM interfaces
(`IVssSnapshotMgmt`/`IVssDifferentialSoftwareSnapshotMgmt`; no `vssadmin`
shell-out). Without `--delete` every volume is listed; with it, only the named
volumes are listed — and with `--apply` every shadow copy stored on each named
volume is deleted, destroying the restore points on it (the diff area
associations stay). A volume is a drive letter (`D:`) or a `\\?\Volume{guid}`
path — what `shadows_delete` actions carry. `--apply` needs `--yes` in `--json`
mode and is logged like every `--apply`.

```json
{"version":1,"volumes":[
  {"volume":"\\\\?\\Volume{1b4e28ba-…}","letters":["D:"],
   "snapshots":3,"used":5368709120,"allocated":8589934592,
   "maximum":17179869184}],
 "applied":true,"deleted":3}
```

- `volumes[]`: `snapshots` shadow copies stored on the volume, `used`/`allocated`
  /`maximum` the diff-area bytes (in use / reserved now / cap; `maximum` is
  18446744073709551615 = u64::MAX for "no cap"), or `error` when the volume could
  not be queried.
- `applied`: `--apply` ran; `deleted`: shadow copies removed across the named
  volumes (0 without `--apply`).
- Errors are an error document (`{"version":1,"error":…}`), exit 1.

## `partmove align-check <disk#> --json`

Read-only; refuses disks partmove cannot work on (not basic GPT). One document: every
partition's residue modulo 1 MiB and modulo 4 KiB, `misaligned` the count off 1 MiB, and
`fix_to` the start a `partmove move` could slide it to when the slide fits (null when
aligned or when neither neighbour gap is big enough):

```json
{"version":1,"disk":4,"sector_size":512,"misaligned":1,
 "parts":[{"number":2,"start":952107008,"length":209715200,"off_mib":8388608,
           "off_4k":0,"fix_to":943718400}]}
```

## `partmove letter|label|set-type|set-attr … --json`

The small write commands. JSON Lines like `move`: a `plan` event, then `dry_run` without
`--apply`; with `--apply --yes` the confirmation gate runs and `done` ends the stream.
`plan` carries a shared header — `op` (`letter` | `label` | `set_type` | `set_attr`),
`disk`, `partition`, `part_id`, `changed`, `target`, `apply` — plus the command's fields.
`changed:false` means the request is already true on disk: the plan is emitted, nothing is
written, no confirmation is asked, and `done` (with `seconds:0`) ends the run even under
`--apply`.

- `letter <disk#> <part#> --set X` adds `{"action":"set","letter":"X:",
  "letters_before":[…],"volume":"\\?\Volume{…}\"}`; `--remove` is the same minus `letter`.
  `--set` mounts the new letter first, then drops the others (the volume is never
  letterless mid-op); a drive letter of the running Windows or of a drive holding a
  pagefile cannot be dropped by either form.
- `label <disk#> <part#> <label>` adds `{"old_label":…,"label":…,"fs":…,"volume":…}`.
- `set-type <disk#> <part#> --type <t>` adds `from_type`/`to_type` and
  `from_name`/`to_name` (the `type_name` strings). On a GPT disk the types are
  GUIDs; on an MBR disk (`--type 0xHH` or an alias like `data`/`recovery`/`esp`)
  the plan adds `"table":"mbr"` and the types are `"0xHH"` bytes, plus `warning`
  when the volume looks BitLocker-encrypted.
- `set-attr <disk#> <part#> [--hidden on|off] …` adds `from_attrs`/`to_attrs` (hex
  strings) and `changes` (`{"hidden":true,…}` — only the flags given). On an MBR
  disk only `--active on|off` is accepted: the plan adds `"table":"mbr"`,
  `changes` is `{"active":bool}`, and when `on` clears the boot flag of other
  primaries they are listed in `clears_active` (Windows partition numbers).
- `done`: `{"event":"done","op":"<op>","seconds":…}`.

A refused change (protected letter, guarded partition without `--force-system`, a `MOVING`
partition, a bad label, a logical/extended partition for `--active`, `--active` on a GPT
disk, MBR type `0x00`/`0x42`/an extended type, or the running Windows' disk for `--active`
even with `--allow-system-disk`) is an `error` event — no `plan` is emitted.
## `partmove convert <disk#> --to gpt|mbr --json`

`partmove convert` switches a **data disk** between MBR and GPT without touching
partition data: every partition keeps its exact byte range, only the partition-table
structures are written. Any disk carrying an active/boot MBR partition or the ESP
this Windows booted from is refused — for the disk that runs Windows itself, the
`--allow-system-disk` route below applies. There is no
journal and no `resume`: re-running `partmove convert` re-derives the plan from the
bytes on disk and finishes a crashed conversion — the disk itself is the record.

JSON Lines. A dry run:

```json
{"event":"plan","op":"convert","disk":4,"from":"mbr","to":"gpt","already":false,
 "disk_guid":"a1b2c3d4-…","signature":2882191156,
 "parts":[
   {"number":1,"start":17408,"length":209715200,"mbr_type":7,"kind":"basic",
    "type_guid":"ebd0a0a2-b9e5-4433-87c0-68b6b72699c7","logical":false,"boot":false},
   {"number":5,"start":729088,"length":629145600,"mbr_type":12,"kind":"basic",
    "type_guid":"ebd0a0a2-b9e5-4433-87c0-68b6b72699c7","logical":true,"boot":false}],
 "dropped":[],
 "checks":[{"id":"style","status":"ok","name":"パーティション形式","detail":"…","fix":"","action":null}],
 "apply":false,
 "target":{"number":4,"model":"Msft Virtual Disk","…":"…"}}
{"event":"dry_run"}
```

- `plan` event:
  - `op` is `convert`. `from`/`to` are `mbr` | `gpt` — the style the disk reads
    as now and the requested one. `already`: the disk is already the target
    style. For `-> gpt` nothing is written (`done` follows `plan` directly);
    for `-> mbr` the GPT areas are still wiped — that wipe is what finishes a
    crashed conversion on re-run, so an "already MBR" plan is not a no-op.
  - `disk_guid`: the GPT disk GUID — minted for `-> gpt`, the disk's existing
    one for `-> mbr`. `signature`: the MBR signature — the existing one for
    `-> gpt`, the one derived from `disk_guid` for `-> mbr`.
  - `parts[]`: every partition the target table will name, in disk-offset
    order. `number` is the Windows partition number (`Get-Partition`);
    `start`/`length` are bytes and **never change in a conversion**.
    `mbr_type` is the source type byte for `-> gpt` and the planned one for
    `-> mbr`; `kind`/`type_guid` are the GPT side (planned for `-> gpt`,
    source for `-> mbr`). `logical`: the partition comes from an MBR EBR chain
    (it becomes a plain GPT entry; MBR output never has `logical:true`).
    `boot`: the MBR 0x80 active flag — a `fail` check accompanies it, `boot`
    stays in the entry so the GUI can mark which partition refused.
  - `dropped[]`: partitions the target table cannot name — only `--to mbr`
    drops anything, and only MSR partitions holding no filesystem (a `warn`
    check says so; an MSR *with* one is a `fail`). Same shape as `parts[]`.
  - `checks[]`: same shape as `allocate`'s. `id` values: `style` (the ok
    summary), `contents` (LDM / Storage Spaces / a MOVING partition — fail),
    `boot` (active/boot MBR flag — fail), `type` (a type with no mapping —
    fail, the detail names it), `gpt-area` (a partition or EBR overlapping the
    GPT metadata areas — fail, `fix` is the exact `partmove move` command),
    `count` (>128 for GPT, >4 for MBR — fail), `limit` (past the
    2^32−1-sector MBR limit — fail), `msr` (the MSR drop — warn or fail),
    plus the host checks `esp` (the ESP this Windows booted from — fail),
    `windows` (the running Windows' partition — fail), `flags` (Get-Partition
    unreadable — fails closed), `bitlocker` (warn), `pagefile` (a pagefile on
    a volume this disk carries — fail).
  - `target`/`apply`: as in `move`'s plan event.
- With `--apply --yes`: `plan`, then `progress` events `phase:"write"` —
  `done`/`total` are **bytes of table structure written** (a few sectors), one
  event per write call, not throttled — then `{"event":"done","seconds":…}`
  after the layout re-read through Windows verified the new style.
- A simulated crash (`--crash-after N`, exit 99) leaves the disk valid in one
  of the two styles by construction; re-running `convert` finishes it.

### `partmove convert <disk#> --to gpt --allow-system-disk --json`

The system-disk route. The conversion itself runs `%windir%\System32\mbr2gpt.exe`;
partmove only plans, checks, gates, logs, verifies and advises. Only `-> gpt` on
the disk that runs the current Windows is allowed: `-> mbr` is refused (Windows 11
is UEFI-only and no standard tool writes BIOS boot code), and `--allow-system-disk`
on any other disk is refused. An already-GPT system disk is a no-op plan.

A dry run:

```json
{"event":"plan","op":"convert","mode":"mbr2gpt","disk":0,"from":"mbr","to":"gpt",
 "already":false,"esp_bytes":104857600,"os_partition":2,"sys_partition":1,
 "parts":[{"number":1,"start":1048576,"length":524288000,"mbr_type":7,
           "kind":"basic","type_guid":"ebd0a0a2-…","logical":false,"boot":true}],
 "checks":[{"id":"style","status":"ok","name":"…","detail":"…","fix":"","action":null},
           {"id":"firmware","status":"ok","name":"…","detail":"…","fix":"","action":null}],
 "apply":false,
 "target":{"number":0,"model":"…","…":"…"}}
{"event":"mbr2gpt","phase":"validate","rc":0,"seconds":0,"logs":"C:\\…\\Temp\\…","tail":"…"}
{"event":"dry_run"}
```

- `plan` event: `op` stays `convert`; `mode:"mbr2gpt"` marks the delegated system
  conversion (there is no `writes` list and no `progress` stream — the byte writes
  are mbr2gpt.exe's). `esp_bytes` is the ESP size the OS partition shrinks by
  (100 MiB on 512e, 260 MiB on 4Kn). `os_partition` is the running Windows'
  partition (mbr2gpt carves the ESP off it), `sys_partition` the active one it
  retires. `parts[]` and `checks[]` keep the usual convert shapes.
- Check `id` values: `style` (ok summary), `contents` (LDM/Storage Spaces — fail),
  `count` (>3 primaries — fail), `extended` (extended container or logicals —
  fail), `active` (not exactly one 0x80 — fail), `type` (an MBR type Windows does
  not map — fail), `gpt-area` (a partition overlapping the GPT metadata areas —
  fail; for the tail, `fix` says how far to shrink the last partition with Disk Management / diskpart, as partmove does not resize or move MBR partitions), `sysdisk` (ok: this disk runs
  Windows), `ospart` (the running Windows' partition resolved + IsBoot — fail
  otherwise), `sysvol` (the active partition is the IsSystem one — fail),
  `bcd` (the BCD default entry resolves to the OS partition on this disk —
  fail), `firmware` (running firmware is BIOS — UEFI or unreadable fail),
  `esp` (`Get-PartitionSupportedSize` leaves room for the ESP + headroom —
  fail), `bitlocker` (protected/locked/converting/unknown fail; suspended warn,
  `fix` is the Suspend-BitLocker command), `preos` (a reserved queue — fail,
  `fix` is `partmove preos --cancel`), `tool` (`mbr2gpt.exe` present — fail),
  `faststart` (fast startup/hibernation on — warn, `fix` is the full-shutdown
  command), `uefi-switch` (always warn: the converted disk boots UEFI only),
  `mode` (ok note that mbr2gpt.exe does the conversion), `validate` (the dry-run
  `mbr2gpt /validate` result — fail on non-zero, detail carries the output tail).
  Unknown host facts fail closed.
- `mbr2gpt` event: one per invocation — `phase:"validate"` runs even on a dry run
  (it writes nothing) and `phase:"convert"` under `--apply`. `rc` is the mbr2gpt
  exit code (0 success / 1 cancelled / 2 internal / 3 init / 4 arguments / 5
  geometry / 6 encrypted volume / 7 layout / 8 ESP creation / 9 boot files / 10
  apply / 100 GPT done but BCD partially unrestored). `seconds` how long it ran,
  `logs` the `/logs:` directory (diagerr.xml, diagwrn.xml, setupact.log,
  setuperr.log), `tail` the last lines of its combined output.
- With `--apply --yes`: `plan`, `mbr2gpt`(validate), `mbr2gpt`(convert), then
  `{"event":"verify","op":"convert","ok":…,"detail":"…"}` from re-reading the
  layout after `IOCTL_DISK_UPDATE_PROPERTIES` (GPT style, every partition's start
  preserved, the OS partition shrunk by the ESP, exactly one new c12a7328 ESP
  inside the old OS extent, 0x27 parts are the recovery type with attributes, the
  old active partition is basic data), then `{"event":"done","seconds":…}`.
  On a non-zero `rc` the layout is still re-read — the `error` event's message
  names the actual style (`mbr` when the disk was left untouched) and the logs.

## `ssdclone clone … --json`

JSON Lines. A dry run:

```json
{"event":"plan","source":{"number":0,"model":"KIOXIA-EXCERIA SATA SSD","serial":"…",
   "bus":"SATA","size":480103981056,"system":true,"removable":false,"style":"GPT",
   "parts":[…]},
 "target":{"number":5,"model":"Msft Virtual Disk","serial":"","bus":"File Backed Virtual",
   "size":4294967296,"system":false,"removable":false,"style":"RAW","parts":[]},
 "disk_guid":"…","grow_c":false,"decrypt":false,"vss":true,"verify":true,
 "encrypted":[{"partition":3,"volume":"C:","letters":["C:"]}],
 "partitions":[
   {"index":1,"type_name":"efi","kind":"efi","length":104857600,"offset":135266304,
    "target_offset":135266304,"method":"raw","method_kind":"raw",
    "copy_bytes":104857600,"left_out":[]},
   {"index":3,"type_name":"data","kind":"basic","length":282947747840,"offset":240123904,
    "target_offset":240123904,"method":"NTFS via VSS, allocated clusters","method_kind":"vss",
    "copy_bytes":160000000000,"left_out":["pagefile.sys 4.00 GiB"]}],
 "unallocated_after":1000000,"apply":false}
{"event":"dry_run"}
```

With `--apply --yes`, in order: `plan`, `vss` (when NTFS volumes are snapshotted), then per
partition `progress`…, `partition_done`, then `done`. `warning`/`error` may appear anywhere
an existing warning/error would:

```json
{"event":"vss","set_id":"{04040404-0404-0404-0404-040404040404}","volumes":2,"writers":9,
 "failed":0,"failed_writers":[]}
{"event":"progress","partition":3,"done":1048576,"total":160000000000,
 "overall_done":1048576,"overall_total":300000000000,"rate":524288000}
{"event":"partition_done","partition":3,"verified":true}
{"event":"done","seconds":61,"moved":false,"extend_c":null,
 "online_cmd":"Set-Disk -Number 1 -IsOffline $false","bitlocker_reenable":false}
```

- `plan` event:
  - `source`/`target`: the disk-identity objects (same shape as `partmove`'s `target`).
  - `encrypted`: BitLocker source partitions. `partition` is the 1-based index, `volume`
    (**addition**) is what `manage-bde` takes (`"C:"`, a volume GUID path with trailing
    backslash, or `"<volume>"`), `letters` the drive letters found (usually one or none).
  - `partitions[].index` is the 1-based GPT entry number (the `#N` of the human plan);
    `method` is the existing human method text, `method_kind` one of `vss`,
    `vss_decrypted`, `raw` (other values may appear, e.g. a `raw (…)` variant is still
    `raw`). A BitLocker partition without `--decrypt` is `raw`: copied whole, still encrypted,
    with the source volume locked while it is read.
  - `copy_bytes`: for `raw` partitions the exact byte count; for `vss`/`vss_decrypted`
    partitions an **estimate from the live volume's bitmap**, before the snapshot exists
    (spec order puts `plan` before `vss`), minus the files `unstable_files` excludes; null
    when the bitmap cannot be read. The exact copy totals for a run come from the
    `progress` events' `overall_total`.
  - `left_out`: files a snapshot does not freeze (the estimate lists them the same way the
    real plan does; it may differ slightly from what the frozen bitmap reports).
  - `apply`: whether this run writes.
- `vss` event: `set_id` (snapshot set GUID, `{…}`-braced), `volumes` frozen, `writers`
  reported, `failed` count, `failed_writers` as text (`'name': state (error)`). Failed
  writers additionally produce `warning` events; `--strict-writers` turns them into an
  `error` that ends the run.
- `progress`: `done`/`total` are the current partition's copied/total bytes;
  `overall_done`/`overall_total` across all partitions (includes zeroed ranges); `rate`
  bytes/s.
- `partition_done`: after each partition's copy+verify; `verified` mirrors `--verify`.
- `done`: `seconds`; `moved` = `--grow-c` actually moved partitions; `extend_c` (null or a
  PowerShell command line) = how to extend C: after booting the target;
  `online_cmd` (a PowerShell command line) = how to bring the target online when it stays
  attached as a second disk (Windows keeps it offline: same disk GUID as the source,
  `OfflineReason=Collision`); `bitlocker_reenable` = a `--decrypt` clone happened:
  re-enable BitLocker on the target.

## `partmove move|allocate … --preos --json` / `partmove preos … --json`

`move --preos` plans and confirms on the host exactly like `move`; `allocate
--preos` (#86) does the same as `allocate`, then — while Windows still runs —
executes the donor `shrink` online (the same `Resize-Partition` the online
path uses) and only then writes the signed queue (on a partition disjoint
from every range the operation writes), stages a WinRE-derived image, and
arms a one-shot BCD entry, last. The queue's `steps_done` therefore starts at
1 whenever a shrink existed — the shrink object stays in `steps[]` for the
record, and the image is only ever asked for the rest (`move`/`extend`; a
queue whose shrink is still pending is refused as stale or crafted). Should
anything after the online shrink fail, the command errors out with nothing
queued or armed and the message says the donor is already smaller and the
freed space sits unallocated. `kind` is `shrink`, `move`, or `extend` (the
same step objects the `allocate` `plan` event uses — a `winre_*` step can
never be queued, and a plan that would need one is refused while it is still
on the host). JSON Lines — the `plan` event is the command's own, then:

```json
{"event":"queue","id":"7c0…","disk":0,"disk_guid":"…","steps_total":4,"steps_done":1,
 "steps":[{"n":1,"kind":"shrink","partition":7,"from_length":…,"new_length":…},
  {"n":2,"kind":"move","partition":7,"type":"ebd0a0a2-…","kind_name":"basic","from":…,"to":…,"length":…},
  {"n":3,"kind":"move","partition":6,"type":"ebd0a0a2-…","kind_name":"basic","from":…,"to":…,"length":…},
  {"n":4,"kind":"extend","partition":5,"from_length":…,"new_length":…}]}
{"event":"queued","id":"7c0…","site":"recovery","site_disk":0,"site_partition":4,
 "wim":"\\Recovery\\disk-manage\\preos.wim","bcd":"{…}"}
```

Inside the image `preos-run` replays the queue through the shared `alloc::run`
composite runner: moves are journaled copies like `move`'s own; the extend is
one `IOCTL_DISK_SET_DRIVE_LAYOUT_EX` for the GPT length while the volume is
down plus `FSCTL_EXTEND_VOLUME` once it resurfaces — diskpart is never used in
PreOS (its NTFS shrink was seen to fail in the image with no diagnosable
output), and there is no PowerShell `Resize-Partition` and no reagentc there.
The extend first checks that the range it grows into is still free and inside
the usable area, and the queue's validation at PreOS start refuses a partition
that none of its steps names lying where the pending steps write (one made
after the reservation, #99).

Hibernation (#99): a Windows "shut down" with fast startup on hibernates its
kernel, which on resume trusts its in-memory partition table and file-system
caches over the disk. Both reservations add the `preos_hibernation` check
(`allocate`'s `checks[]`; `move --preos` turns a `warn` into a `warning`
event and a `fail` into the error): `fail` with `hibernate_off` when the
running Windows' system volume is BitLocker-encrypted and its hiberfil.sys
exists (the image has no BitLocker driver, so PreOS could not tell whether
that Windows is hibernated), `warn` when hibernation or fast startup is on
(restart, do not shut down), else `ok`. The reservation records the system
partition beside the queue (`windows.txt`: disk GUID, partition GUID,
`hiberfil|nohiberfil`). Before its first write `preos-run` reads every
mounted volume's hiberfil.sys signature (`HIBR`/`hibr`/`HORM`/`RSTR`/`rstr`/`wake`/`WAKE`/`watr`
= an image) and refuses when the reserving Windows' system volume holds an
image or cannot be checked (an encrypted one passes only when it had no
hiberfil.sys at the reservation; a partition MOVING mid-run is the run's own),
or another readable volume holds one. A refusal writes
**nothing** — no `result.txt`, no log, no re-arm (the queue volume, often the
ESP, is one that Windows had mounted) — and reboots, so the hibernated
Windows resumes onto the disks as it left them. `preos --status` then
reports `queued` with `armed` null: `preos --rearm` and a restart run it.
While a C: move is in flight the boot default is pinned to the image (#63),
so the check is logged, not enforced — the boot that pinned passed it.

`partmove preos --status --json` emits one document. `status` is `idle` (no
reservation), `queued` (queue written, no journal yet; `armed` null means the
reserved boot was spent without a run — e.g. the hibernation refusal above —
and `preos --rearm` arms it again), `interrupted` (a journal
exists but no result — a power loss/reboot mid-run; `armed` set means PreOS
re-armed itself and the next restart resumes, otherwise `preos --rearm` re-arms the
same image), `done` / `failed` (a `result.txt` exists), or `missing` (the state
file's queue is gone). `armed` is the one-shot BCD entry guid when set;
`journal` says a progress journal exists; `queue`/`result` carry the parsed
files when present:

```json
{"version":1,"command":"preos","status":"done","armed":null,"journal":false,
 "queue":{"id":"7c0…","disk_guid":"…","steps_total":1,"steps_done":1,"steps":[…]},
 "result":{"id":"7c0…","status":"ok","time":"2026-10-27T03:14:15Z",
   "steps_done":1,"steps_total":1,"message":""}}
```

`preos --cancel --json` emits `{"event":"cancelled"}` (refused with an error while a move is half done: `interrupted`, or `failed` with a journal); after a failed run with a move in flight, `--rearm` removes `result.txt` and re-arms; `preos --rearm --json`
emits `{"event":"armed","message":"…"}`. A GUI "restart and run" action is just
`move --preos --apply --yes` (or `allocate … --preos --apply --yes`) followed by
a system restart — no extra plumbing.

## `partmove media … --json`

`partmove media (--to <letter>: | --dir <folder> [--iso <file>] | --iso <file>)
[--overwrite]` builds bootable WinPE media (UEFI x64 only) from the local
winre.wim. The dry run emits `plan` then `dry_run` like every other command;
`--apply` re-emits `plan` and goes through the confirmation gate. `dest` is
`volume` for `--to`, `dir` for `--dir`, `iso` for `--iso` alone (its tree is
built in a staging dir that is removed afterwards). `files[]` is the media
tree in write order — the generated BCD is always last — with each file's
byte size and source description; `bytes` is their total, `free` the
destination volume's free space. `iso`/`oscdimg` appear when an .iso is
requested (`oscdimg:null` = looked for, not found). `target_disk` is the disk
identity the confirmation gate shows (the .iso's volume's disk when an .iso
is built, else the tree's).

```json
{"event":"plan","op":"media","dest":"volume","target":"E:\\",
 "wim_source":"C:\\Windows\\System32\\Recovery\\Winre.wim","wim_bytes":587202560,
 "files":[
  {"path":"EFI\\Boot\\bootx64.efi","bytes":1740808,"src":"C:\\Windows\\Boot\\EFI\\bootmgfw.efi"},
  {"path":"boot\\boot.sdi","bytes":3170304,"src":"C:\\Windows\\Boot\\DVD\\EFI\\boot.sdi"},
  {"path":"sources\\boot.wim","bytes":592000000,"src":"C:\\Windows\\…\\Winre.wim (staged)"},
  {"path":"EFI\\Microsoft\\Boot\\BCD","bytes":0,"src":"generated (bcdedit /createstore)"}],
 "bytes":597000000,"free":15000000000,"target_disk":{"number":3,…},"apply":false}
{"event":"dry_run"}
```

Refusals are `error` events like everywhere: non-FAT32 `--to`, a volume on the
system disk, the PreOS queue's volume, insufficient free space, existing files
without `--overwrite`, a non-empty `--dir`, a missing oscdimg/efisys.bin for
`--iso`, a non-elevated shell, a non-x64 build, and a missing winre.wim all
fail before anything is staged or written.

## `partmove diag [--out <zip>] --json`

Read-only: collects a problem-report bundle and emits one `diag` event when
the zip is written (there is no `plan` / `--apply`: nothing on any disk, the
BCD or WinRE is changed). `zip` is the absolute path written (default:
`disk-manage-diag-<time>.zip` in the current folder; an existing `--out` is
refused). `files[]` lists every entry in manifest order: `name` is its path
inside the zip, `what` a description, and either `bytes` (its size after
redaction) or `error` (why it could not be collected — a tool that failed or
hit its deadline). Serial numbers, the user name (also inside
`\Users\<name>` paths) and the computer name are replaced with
`<serial-N>`, `<user>` and `<computer>` before anything is written.

```json
{"event":"diag","zip":"D:\\reports\\disk-manage-diag-20261028-120000.zip",
 "files":[
  {"name":"system.txt","what":"partmove version, Windows build, firmware, elevation","bytes":182,"error":null},
  {"name":"disks.txt","what":"partmove disks","bytes":2410,"error":null},
  {"name":"reagentc-info.txt","what":"reagentc /info","bytes":null,"error":"powershell did not finish within 120 s"}]}
```

Failures that stop the whole bundle (an existing
`--out`, the zip itself failing) are `error` events like everywhere. A
non-elevated shell is not refused: what needs elevation lands as `error`
entries, and `system.txt` says `elevated: False`.

## Deviations from GUI-SPEC (authoritative list)

1. `volumes_error` on `disks`/`list` documents (volume enumeration failure reporting).
2. `disk_guid`, `chunk` on the `journal` document; `exists:true` + `error` for an
   unparseable journal file.
3. `kind` on the `move`/`resume` `plan` event (the normalized kind; spec shows `type_name`).
   `partition` may be null on `resume`.
4. `volume` inside `plan.encrypted[]` of `ssdclone` (the manage-bde volume name).
5. `plan` for `ssdclone` is emitted **before** the VSS snapshot is taken (spec order), so
   `copy_bytes`/`left_out` of VSS partitions are live-bitmap estimates even with `--apply`;
   the snapshot's real numbers appear only in `progress`/`partition_done` totals.
6. `usable_start`/`usable_end` are null (not absent) on non-GPT disks; `physical_sector_size`
   is null when the device does not report it; partition `bitlocker` is null when the first
   sector cannot be read.
7. Usage errors (bad flags/arguments, exit 2) print the human usage on stderr, not JSON.
8. `kind` on the `journal` document (`move` | `alloc`) and the whole `allocate` section.
9. `partitions`/`free` are populated on MBR disks too (GUI home screen lists them);
   `usable_start`/`usable_end` stay null there.
10. `checks[].action` on the `allocate` plan and the whole `partmove pagefile` section.
11. `op` on `plan` events and the whole `create`/`delete`/`format`/`resize` sections; the
    `progress` phase `format` (percent, not bytes) is new to those.
12. `attrs` on each partition object (GPT attribute bits as a hex string — additive, no
    field removed), and the whole `align-check` / `letter` / `label` / `set-type` /
    `set-attr` sections.
13. The whole `convert` section; its `progress` phase `write` is emitted per
    write call, unthrottled (bounded by the handful of table-structure writes).
14. `total` on the `journal` document and its `inner` object: the bytes a move's copy
    sequence covers (`length` for a full copy or a pre-NTFS-sparse journal, less when
    free clusters are skipped); `progress`/`overall_total` report the same totals.
15. The whole `partmove copy` section. Like `ssdclone`, its `plan` is emitted
    before any VSS snapshot exists, so `copy_bytes`/`left_out` of a `vss` method
    are live-bitmap estimates even with `--apply`.
16. The whole `wipe` / `recover` sections; the `progress` phases `wipe`,
    `verify` and `scan` are new, as is the `candidates` event.
17. The `blocker_*`/`shrink_offline` check ids and the `hibernate_off` /
    `shadows_delete` action kinds on `allocate`/`resize` plans, and the whole
    `hibernate` / `shadows` sections.
18. The whole PreOS section: `queue`/`queued` events on `move --preos`, the
    `preos --status` document, and `cancelled`/`armed` events.
19. The whole `media` section: the `media` `plan` event with its `dest`/
    `files[]`/`wim_source`/`iso`/`oscdimg` fields.
