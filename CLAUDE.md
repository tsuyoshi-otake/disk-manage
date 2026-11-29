# disk-manage

Two Windows CLIs in one Rust crate (`partmove`): `partmove` slides a GPT partition with its data
to another offset on the same disk; `ssdclone` clones the running system disk to another disk.
README.md (Japanese) is the user-facing doc: usage, safety design, verification results.

## Never touch the dev host's real disks

- Disk 0 of the dev machine is its only system SSD (C:, D:, recovery). Never run either tool with
  `--apply` against a real disk, and never write to disk 0 by any other means, without the user's
  explicit consent for that specific operation.
- All destructive testing happens on VHDX files or VMware virtual disks. Before passing a disk
  number, check with `Get-Disk` that it is the VHDX/virtual disk you just attached.
- C: is short on space: scratch VHDXs live in `X:\disk-manage-testenv`, the VMware test VM in
  `X:\Virtual Machines\ssdclone-test`. Do not put large files under the repo.

## Layout

- `src/lib.rs` re-exports the Win32-free core, so it can be tested on an in-memory disk:
  - `engine.rs`: the move algorithm (plan, journal, chunked copy, resume).
  - `alloc.rs`: `partmove allocate`, a composite journal driving engine moves: shrink the
    donor (Resize-Partition), slide it and the in-between partitions right, extend the
    target. One journal text file covers every step plus the in-flight inner move journal,
    so resume after a crash mid-move works. All step GUIDs are validated against the
    current disk before any real op runs.
  - `partops.rs`: `partmove create`/`delete`/`format` planning — the first-fit free-extent
    search, the GPT entry a create writes, and the protection refusals (ESP/MSR/recovery,
    pagefile, BitLocker; never the running Windows' partition or its boot ESP).
  - `copy.rs`: `partmove copy` planning — one partition onto free space of another GPT
    disk (create-style placement via `partops::place`, --size grow rules, refusals) and
    the copy-then-publish order: the GPT entry is written only after the data verifies.
  - `convert.rs`: `partmove convert` (data-disk MBR <-> GPT) — MBR/EBR parsing, GPT
    building, type maps, refusal rules, and the crash-safe write order (backup GPT,
    primary GPT, protective MBR last / real MBR first then wipe GPT remnants). The
    MBR parse keeps every primary's slot and each logical's EBR LBA, which also
    drives the MBR attribute commands: `mbr_type_write`/`mbr_active_write` plan a
    `MbrAttr` (one sector, byte edits, the primary slots an `active on` clears),
    `patch`/`same_table`/`same_geometry` are the write and its invariants.
  - `sysconvert.rs`: the system-disk MBR -> GPT path (`convert <disk> --to gpt
    --allow-system-disk`). The conversion itself is delegated to Windows'
    `%windir%\System32\mbr2gpt.exe` — this module only plans, checks, and verifies:
    firmware/BitLocker/PreOS/fast-startup facts, Microsoft's /allowFullOS
    prerequisites expressed as `alloc::Check`s (<=3 primaries, no extended/logical,
    exactly one active, GPT areas free, ESP shrink room, BCD osdevice, mbr2gpt
    presence), exit-code meanings (ja/en), and `verify_after` comparing the before
    MBR layout with the after GPT layout. Fail closed when a host fact is unknown.
  - `attr.rs`: `partmove letter|label|set-type|set-attr|align-check` planning —
    on/off parsing, GPT type names and attribute bits, `parse_mbr_type`
    (hex byte or data/recovery/esp alias), `mbr_type_name`, the alignment math.
  - `pagefile.rs`: PagingFiles entries: which moved drives hold a pagefile (configured vs
    reboot pending) and what `partmove pagefile --off` writes. Allocate's pagefile check
    carries an `action` (pagefile_off / reboot) that the GUI offers as a button. Never run
    `partmove pagefile --apply` on the dev host: it changes the host's virtual memory setting.
  - `wipe.rs`: `partmove wipe` — the zero-fill and read-back verify loops plus the
    whole-disk refusals (the running Windows' disk is a Fail no flag downgrades).
    A partition wipe shares delete's refusal matrix via `partops::Op::Wipe` and
    never writes outside its range, so a crash leaves the GPT entry intact; a
    whole-disk wipe writes front to back so the table is gone first.
  - `recover.rs`: `partmove recover` — deleted-partition candidates in unallocated
    space only: boot-sector detection and BPB/backup/$MFT/exFAT-checksum
    validation, confidence and labels, and the restore checks (inside the usable
    area, sector aligned, no overlap, free slot). The restore itself is a plain
    `create_partition` (basic data, fresh GUID) in main.rs.
  - `check.rs`: `partmove check` (issue #83) — the Win32-free rules around
    chkdsk: the refusal checks (no covering volume / non-NTFS / NTFS with no
    drive letter / BitLocker locked or mid-conversion / the running Windows'
    partition — repair Fails, a read-only look only Warns; every unknown fails
    closed), the `Verdict` exit-code mapping (0 clean / 1 repaired / 2 cleanup /
    3 errors), the chkdsk-output summary, and the `--surface` read pass over a
    `ReadAt` (1 MiB blocks, contiguous unreadable blocks merged into
    offset/length ranges, throttled progress, never writes). main.rs runs
    chkdsk itself, or `/f /x` under `--repair --apply --yes`.
  - `fsconvert.rs`: `partmove fsconvert` (issue #82) — FAT/FAT32 -> NTFS
    in place via Windows' `convert <X>: /fs:ntfs /x` (volume checks are pure:
    source FAT/FAT32, a letter, ~1%-of-used + 50 MiB headroom, dirty warns ->
    check --repair). Stage 2 adds NTFS -> FAT32 (`--to fat32 --stage`): the
    `recluster` pattern — verified stage on another NTFS volume, FormatEx
    FAT32, move back — with the `kind=fsconvert` journal (steps, moved tally,
    `drops`: the accepted-loss rels a resumed run still drops). The pure side
    holds the FAT name/path legality, the loss classification (ADS/ACL/hard
    link/link/EFS/compressed/sparse/bad name/long path — refused without
    --accept-loss, warned with it; files over 4 GiB refuse always), the
    FormatEx size band (32 GiB ceiling, ~32 MiB floor for 65525 clusters), and
    the format-step stage re-tally. `Fs::carries` (fmove) drops what cannot
    reach FAT32; `winfs::scan_fat` classifies the pre-scan and `copy`/`hash`/
    `dir_meta` take plain paths when the destination volume is FAT. Partition
    protections come from `partops::protect_checks(Op::FsConvert)` either way.
  - `fmove.rs`: the cross-volume file move behind split/merge (#17) over an `Fs` trait: each
    file is copied to `<name>.dm-partial`, SHA-256 compared, renamed, and only then is the source
    deleted, so a crash leaves every file whole on at least one side; on a rerun a name present on
    both sides is hashed again and the source goes only if they match.
  - `splitmerge.rs`: `partmove split` / `merge` (#17) — plans (split: shrink P, create Q in its
    tail, move each folder; merge: move B's root into `A:\_merged_<label>`, delete B, extend A),
    the `kind=split|merge` journal and the step runner; every step accepts its own result on redo
    (create finishes a half-made Q; delete refuses while B holds anything but ROOT_SKIP).
  - `recluster.rs`: `partmove recluster` (#84) — changes an NTFS volume's cluster size by
    staging every file on another NTFS volume (fmove), reformatting at the new size (same
    GPT entry, label, letters), and moving them back. The `kind=recluster` journal records
    the stage tally; the format step re-verifies it and refuses a damaged stage, and each
    step accepts its own result on redo (format is skipped once the cluster size took).
  - `image.rs`: `partmove backup` / `restore` / `image-info` (#85) —
    the `.pmimg` format: a 128-byte header (magic `PMIMG`, version, sector size, NTFS
    geometry, source disk/partition/type GUIDs, attributes, partition length, data bytes,
    extent count), a 24-byte-per-slot extent table, the body (raw extents, or fixed
    1 MiB deflate blocks per extent when `--compress`; `stored==0` marks zero-fill for
    files a snapshot does not freeze), and a whole-image SHA-256 trailer. `verify_file`
    walks the lot — malformed lengths/overflows/overlaps/truncation, bad block chains,
    a hash mismatch — before a restore writes anything. `backup_checks` (NTFS, not
    MOVING/BitLocker, output not on the imaged partition, destination free space) and
    `restore_plan` (new-partition placement via `partops::place`, `--part` overwrite of
    a same-or-bigger partition, `--size` grow, `--keep-guids` collision refusals,
    `grow_fs`) are pure. main.rs writes `<file>.tmp`, re-reads + verifies, then
    renames durably; a `--part` restore locks/dismounts the mounted volume, writes,
    and extends the remounted NTFS via `FSCTL_EXTEND_VOLUME` (the fs wants the new
    size in sectors as the input buffer — NULL comes back ERROR_INVALID_PARAMETER);
    `--new` publishes at the image's length then `Resize-Partition`s for the grow.
    Version 2 adds a 128-byte `head2` (image id, base id + base trailer SHA-256,
    block size/count, recorded base file name, created) and, after the body, a
    used-block bitmap + per-block SHA-256 map over `block_size(cluster)`-sized
    blocks (1 MiB, rounded up to the cluster size). `backup --base` verifies the
    base, then stores only map blocks whose contents or usage changed — the base
    is never written. `FLAG_INCR` marks an incremental; its extents are whole
    changed blocks (uncovered ranges zeroed to match the hashed domain), while a
    full's extents stay used-byte runs. A version-1 image stays readable and can
    anchor a chain: `map_from_extents` re-derives its map by reading its stored
    extents (`BlockHasher` hashes each block's whole logical content — gaps and
    tails zero-filled — so an intra-block move is still a change). Restore walks
    the recorded base names back to the full root (`--base` overrides the tip's
    link only), verifies every member's trailer + `link_ok` (child's base_sha and
    base_id vs the parent's — a v1 parent has no id, so the hash alone carries it)
    + `same_source` (disk/partition GUIDs, length, sector size, NTFS geometry)
    before writing, and `resolve` picks the newest member storing each block the
    tip's map marks used.
  - `schedule.rs`: `partmove schedule` (#85) — scheduled backups driven by Task
    Scheduler. The pure half: the `kind=schedule` definition file
    (`%ProgramData%\disk-manage\schedules\<name>.txt`, `.tmp` + durable rename),
    strict name/`HH:MM`/weekly/absolute-dir validation, the schtasks `/XML`
    document (SYSTEM principal, CalendarTrigger at the computed next run),
    next-run civil-time maths, the strict `<name>-YYYYMMDD-HHMMSS-full|incr.pmimg`
    name match (a prefix twin like `data-x` is never owned), the recorded-name +
    `link_ok` chain build over head-parsed candidates, the full/incremental
    decision (no whole chain, `full_every` reached, broken link, or geometry
    moved => full), and chain-granular retention (`keep_chains` newest survive
    whole; older chains delete tip-to-root so a mid-delete crash leaves a
    restorable prefix — and only ever after a new full verifies + publishes, so
    the destination transiently needs keep+1 chains of room). main.rs adds the
    Win32 half: `add` requires the running exe to be the normalized installed
    path under %ProgramW6432% (a task runs it as SYSTEM — a user-writable binary
    is a privilege escalation), warns when the destination volume cannot persist
    ACLs (FAT/exFAT: the image DACL cannot be applied), secures
    %ProgramData%\disk-manage + schedules + logs with the protected DACL
    (SY/BA only, no inheritance) and creates the definition and the task XML
    with CREATE_NEW (never a pre-existing file's DACL) then acl_check's them.
    The destination chain (`sched_dest_chain`): --dir and each folder above it
    up to the drive root is checked by `win::trusted_dir`, which opens a
    handle without following a reparse point and requires a plain directory
    plus acl_check's rules on an ACL volume. `add` creates a missing --dir
    with `create_dir_secure` (CreateDirectoryW under the SY/BA descriptor,
    never adopting one that appeared) and refuses an existing folder that
    fails. The definition records `dest_volume`, the `\\?\Volume{GUID}` of
    --dir's drive root (`sched_dest_volume`, probed at the root), and
    `dest_key`, the SHA-256 of `<dir>\<name>.dest-key`: 32 CSPRNG bytes
    (`win::random_bytes`) that add writes CREATE_NEW, SY/BA-only. Existing
    directories under %ProgramData% are re-owned through a
    MAXIMUM_ALLOWED handle, because SetSecurityInfo on one never propagates
    into children someone planted.
    `run` re-checks the whole trust chain (root, schedules, logs, definition:
    not a reparse point, owner SY or BA, no write-capable ACE to any other SID,
    any non-allow/deny ACE type refused — a user-editable path could aim a
    SYSTEM image anywhere) before opening the definition, refuses when the
    drive no longer holds `dest_volume` (a user's stick can take a free letter),
    re-proves the destination chain, then refuses unless the key file is plain,
    passes acl_check and hashes to `dest_key` (`sched_dest_key`: the volume GUID
    is public and a byte copy keeps it), and counts only acl_check-passing
    files as candidates. `backup_apply`'s `sched` callback repeats the volume
    (of the new `.tmp`'s handle, `win::volume_of_handle`, and of the letter),
    chain and key checks right after the `.tmp` is created, before its first
    byte: the snapshot and an incremental's hash pass can take minutes,
    holds `<name>.lock`
    shared-nothing, resolves the source by disk+partition GUIDs (exactly one
    must match), shares `backup`'s used-space estimate, runs `backup_apply`
    with `protect` (the `.tmp` image gets the same SY/BA DACL on ACL-capable
    volumes — it can hold admin-only content), and writes `<name>.last.txt`;
    `list` surfaces that record. `remove` deletes task + definition, never an
    image. `tests/schedule_pbt.rs` proves the invariants on random candidate
    sets including prefix twins.
  - `guid.rs`: GUIDs, including the `MOVING` type GUID.
  - `gpt.rs`: parse and build GPT.
  - `clone.rs`: NTFS bitmap to extents, `copy_extents` with verify, `mark_runs`, `Zeros`.
  - `ntfs.rs`: the NTFS $Bitmap read back off a locked + dismounted volume's raw
    sectors (FSCTL_GET_VOLUME_BITMAP fails on a locked volume, so move parses the
    MFT itself). Anything unexpected yields None and the move copies everything.
  - `ntfsmap.rs`: `partmove ntfs-map` (#13 stage B), the base of the offline shrink.
    It builds the whole-volume NTFS map off a quiescent volume's raw sectors:
    - every in-use MFT record, with fixups, attribute lists and extension
      records, including $MFT's own extension records;
    - every non-resident attribute segment's runs.

    `check` holds the map against $Bitmap:
    - no cluster is owned twice;
    - the runs' union is exactly $Bitmap;
    - $MFT:$BITMAP matches the records' in-use flags;
    - segments tile their VCNs and sizes fit;
    - attribute lists and extension records point at each other.

    `health` reads the $Volume flags, the $LogFile restart area and the
    hiberfil.sys signature (via `preos::hiber_image`). `host_checks` holds the
    refusals: BitLocker (ciphertext), non-NTFS, a boot sector that does not fit
    the partition, and the running Windows. `Verdict` gives the exit code:
    0 clean, 2 not quiescent, 3 inconsistent.

    Anything the walk does not fully understand is an error, never a guess.
    main.rs locks + dismounts the volume for the walk. A lock refused because
    files are open fails the run, and nothing is dismounted. `testvol` builds
    the synthetic volumes the unit tests walk.
  - `shrink.rs`: the offline NTFS shrink planner (#13 B-2b), pure. `plan(map,
    bitmap, new)` picks which allocated clusters at or past the new end move
    into free space below it, and each touched segment's whole new runlist,
    one record's steps adjacent (spec/NtfsShrink.tla). Refusals: the boot
    area, $MFT's first run, $MFTMirr, $BadClus, no room, a runlist that would
    outgrow its record. `apply` replays a plan on an in-memory map + bitmap;
    `tests/shrink_pbt.rs` proves every plan either refuses rightly or leaves
    a map that checks clean below `tail` with every file's bytes intact.
  - `shrinkrun.rs`: the offline shrink engine (#13 B-2c) over a `Dev` (whole-
    sector reads/writes, the layout, one set_part for length + type) and a
    `Store` (the plan file + the journal). The plan is an immutable `Job` text
    (`kind=ntfs-shrink-plan`); the `kind=ntfs-shrink` journal names its
    SHA-256 and holds the phase (hide/move/finish), `done`, the finish
    sub-step and a WAL record image (with its own SHA). v1 refuses a plan that
    moves `$MFT`'s data or a split `$MFTMirr`/`$Bitmap`. Order per
    spec/NtfsShrink.tla: MOVING + mask both boot sectors; per step copy,
    record image from the record as it is now -> WAL -> record (+ mirror for
    records < `mirr_records`), $Bitmap bits, done; finish: $Bitmap cut (data
    size rounded to 8 bytes, every bit past the last cluster set — what
    Windows' format leaves), `$Bad` trim, primary total sectors, backup copied
    from it, re-walk + check at the new size, unmask backup then primary, one
    set_part. A primary found unmasked leaves only the GPT. `tests/shrinkrun_pbt.rs`
    cuts power after random writes/saves (a torn write lands as a sector
    prefix) and checks MountableIsWhole after every cut, then the GPT, the
    sizes, the backup, $MFTMirr, the $Bitmap tail and every file's bytes;
    testvol's `random_vol` puts $LogFile at the end now and then so mirrored
    records move. main.rs `ntfs-shrink` (+ `resume` on `kind=ntfs-shrink`,
    the disk found by GUID): the ntfs-map host checks, a VSS refusal
    (`vss::shadow_ties`: snapshots of the volume or diff areas on it — volsnap
    tracks cluster offsets), the journal refused on the target volume, then
    lock + dismount for the whole run (walk, clean + quiescent gate, plan,
    gate, engine); `ShrinkDev` copies through aligned buffers and its
    set_part is `Disk::set_part_length_type` (one layout write). A 1 KiB
    record on a 4Kn disk shares its sector: record I/O goes through
    `read_bytes`/`write_bytes` (read-modify-write of the covering sectors;
    the volume is locked and a sector lands whole); random_vol makes 4Kn
    volumes a quarter of the time. A journal still in Hide is `rehide`d
    on resume: the volume may have been mounted and changed (a crash before
    the masks), so it is walked again through the masks and gets a fresh plan
    when clean + quiescent; otherwise the hide is undone (unmask, original
    type, journal removed — nothing has moved yet). `resume` re-checks the
    journal is off the target volume before locking it.
    `walk_plan` is the one walk every shrink plans from (host run, rehide,
    PreOS): map, consistent, quiescent, NTFS filling the partition, no VSS
    store file (`vss_stores`: `{guid}{3808876b-...}` in System Volume
    Information; the bare catalog is fine), `room_check` (the new size keeps
    `keep` clusters free), then the plan. `keep` = `keep_clusters`: NTFS's
    TotalReserved (FSCTL_GET_NTFS_VOLUME_DATA via `win::ntfs_cluster_counts`
    — Windows' reserved storage, ~7 GB on C:; a few MiB on a data volume) +
    `RESERVE_SLACK` 256 MiB when the volume holds
    `\Windows\System32\ntoskrnl.exe`. Only the mounted NTFS knows it: the host reads
    it before the lock (a `reserve` Check), PreOS before its lock (unreadable
    fails), and the plan file's `keep=` carries it to rehide. Without it a
    VM C: was shrunk to 0 usable bytes and Windows could write nothing
    (Search, State Repository and scripts failed — no fs damage). `--preos` queues
    an `alloc::Step::NtfsShrink` (pending allowed; replayed like a resize,
    MOVING tolerated at its from_len): the host estimates from a racy live
    read (a planner refusal fails, a read error only warns), PreOS's
    `PreosOps::ntfs_shrink` keeps shrinkrun's journal as `shrink.txt` (+
    `.plan`) next to the queue — present: resume (rehide in Hide); absent:
    at new_len is done, at from_len lock + walk_plan + begin + run.
    `move_in_flight`/`cancel_refusal`/`rearm_plan` count shrink.txt as in
    flight.
    Mapping-pair lengths are signed to Windows: `80` reads as -128 and chkdsk
    calls the attribute corrupt, so `encode_runs` sizes lengths with a sign
    bit and `decode_runs` refuses a length with its top bit set (a PBT that
    encodes and decodes with the same code cannot see this — only the VHDX
    test did).
  - `support.rs`: which disks are accepted (basic GPT only; no MBR, LDM, Storage Spaces; same
    logical sector size on both sides of a clone).
  - `bitlocker.rs`: the `-FVE-FS-` check and the guidance printed when ssdclone refuses.
  - `layout.rs`: `ssdclone --grow-c` placement (`grow_after`) and the NTFS hidden-sectors fix.
  - `preos.rs`: PreOS execution (issue #14) — the signed queue (`kind=preos` text +
    SHA-256 trailer), where it may live (ESP → recovery → data → another disk, disjoint
    from every range the op writes, verified at queue time and again at PreOS start),
    `result.txt`, and the composite runner over `alloc::run` — steps may be Move,
    done Shrink, Extend, or NtfsShrink (#13, the offline shrink) (issue #86; `allocate --preos` shrinks the donor online
    on the host while reserving — the image's diskpart was seen to fail an NTFS
    shrink with no diagnosable output — and records the step done=1 in the queue;
    a queue whose shrink is still pending is refused as stale by
    `Journal::validate` and again by `preos::run`. The queued extend runs in the
    image as `Disk::set_part_length` (one IOCTL_DISK_SET_DRIVE_LAYOUT_EX while the
    volume is locked+dismounted) then `win::extend_volume` (FSCTL_EXTEND_VOLUME)
    after the remount wait — the restore --part flow; `alloc::resize_step`
    accepts a partition already at new_len only when the NTFS on it reaches the
    end, so a crash between the halves redoes just the filesystem extend. The
    Winre* bracket can never be queued — no reagentc in PreOS — and nothing in
    PreOS calls diskpart or PowerShell). `Journal::validate` replays each
    partition's (start, length) states through the queued steps: the live disk may
    sit at any reachable state no earlier than the done prefix, and an `inner`
    journal delegates its partition's check to the engine; a partition no step
    names must not lie where the pending steps write (a move's source and
    destination, a resize's extent at its largest), and `extend_refusal`
    re-checks the grown range right before the GPT write (#99). Hibernation
    (#99): the reservation writes `windows.txt` (`WindowsRef`: the reserving
    Windows' system partition GUIDs + whether hiberfil.sys existed, and a
    `checked` line per other BitLocker partition) and adds two checks, also on
    `move --preos --json`'s plan (`json::plan_checks`) so the GUI shows the
    remedy: `preos_hibernation` (encrypted system volume + hiberfil.sys fails
    with `hibernate_off` — PreOS has no BitLocker driver to read it — else
    hibernation/fast startup warns: restart, not shut down) and
    `preos_encrypted` (`preos_encrypted_scan`: every other BitLocker partition
    must be unlocked with no hibernation image, on a GPT disk; one masked by
    an in-flight PreOS move stays listed) and `preos_other_hiber` (the same
    scan reads every plain volume's hiberfil.sys: an image or an unreadable
    one fails before the reservation writes or shrinks anything, and so does
    an NTFS partition with no volume surfaced; an encrypted volume holding
    `\Windows\System32\ntoskrnl.exe` is never vouched for — a check now
    cannot outlast a later boot + hibernate PreOS cannot see; a disk that
    cannot be opened or listed fails `preos_encrypted`, an empty card-reader
    slot — `win::no_media` — is skipped). `--rearm` re-runs all three and rewrites
    windows.txt. Before its first
    write `preos-run` reads every mounted volume's hiberfil.sys signature
    (`hiber_image`: HIBR/hibr/HORM/RSTR/rstr/wake/WAKE/watr; a successful
    resume zeroes the header page, so anything else is no image — failing
    closed on it would refuse every run after a resume) and every partition's
    first sector; `hibernation_refusal`
    refuses when the reserving Windows
    is hibernated or its system volume cannot be checked, another volume
    holds an image or an unreadable hiberfil.sys, a BitLocker partition is
    not `checked` (`unchecked_encrypted`), or a disk cannot be inventoried
    (open/layout errors other than not-found / no medium) — and the refusal
    writes nothing at all, not even
    result.txt (the queue volume was mounted by the hibernated kernel; its
    stale FAT/MFT could cross-link a new file), so `--status` shows the queue
    unarmed and `--rearm` takes it. The reserving Windows' own volume is not
    checked while pinned — verified: default.txt plus {bootmgr}'s default
    being this boot's entry (`preos_pin_holds`) — or while the system
    partition is MOVING: a refusal would loop or strand C:. While pinned,
    every other cause still refuses (another Windows can hibernate after the
    pin; the message says to start it from the boot menu and shut it down,
    and the pinned boot comes back and continues the move). MOVING without
    the pin waives every cause, as a refusal would hand the next boot to the
    Windows on the half-moved C: (spec HiberRefuseOther, SysMoveSelfArm's
    Completes). With an encrypted C: PreOS trusts the
    reservation's (or rearm's) "nohiberfil": hibernation turned on after that
    goes unseen (README's limit). `partmove move --preos`
    / `allocate --preos` reserve on the host; `partmove preos-run` in the staged
    WinRE-derived image runs it and `wpeutil reboot`s; `preos
    --status/--cancel/--rearm` manage the reservation. `merge --preos` (#86,
    docs/design/86-preos-ops.md) queues `Files` (fmove B's root into
    `A:\_merged_<label>`), `Delete` and `Extend`: the host scan passes files
    only `Problem::in_use` refused (a Warn), PreOS's `PreosOps::files` scans
    again and checks A's room before the first file (refusing moves nothing),
    `delete` refuses anything but ROOT_SKIP left. Roots resolve by disk +
    offset (`preos_root`). In the replay a Delete target missing from the disk
    is accepted only at index <= done (`gone`), and no later step may name it;
    `alloc::delete_step` accepts gone-with-nothing-in-its-range as done.
    Pending Files write both volumes whole (`write_ranges`). `split --preos`
    (#86, same design) runs the donor shrink and Q's create/format on the host
    while reserving — a `kind=split` journal whose last step is `Reserve`
    (P's GUID + pre-shrink length, Q's GUID, the (src,dst) folder pairs) —
    then writes the queue `preos_queue` translates: the run resize/create as a
    done `Shrink`/`alloc::Step::Create` prefix and the folders as `Files`.
    A pending `Create` is refused like a pending `Shrink` (host-only step —
    `alloc::run` never executes it); its replay state is "absent -> (start,len)"
    so the disk must show the partition exactly where the queue put it. The
    reserve step's redo reuses a same-disk-GUID/steps/done queue already
    written (`preos_reserve_or_reuse` -> `preos_rearm_queue`: re-validate,
    refresh windows.txt, re-stage the image when missing, re-arm the BCD) —
    a queue a run started or a different op's is the usual refusal. On the
    running Windows' partition `split --preos` warns instead of refusing, and
    `splitmerge::c_folder_refusal` rejects the folders Windows needs (Windows,
    Program Files, ProgramData, Recovery, the Users container, profile roots,
    AppData, known-folder roots); `preos_busy` shares the in-use-file Warn.
    `preos::rearm_plan` also re-arms a failed run with nothing in flight, but
    only while `Journal::validate` still passes on the live disk
    (`queue_valid` from `preos_rearm`).
  - `media.rs`: `partmove media` (issue #14) — hand-booted WinPE media built from the same
    local winre.wim: the four-file UEFI tree (bootx64.efi, boot.sdi, boot.wim, generated
    BCD last), the --to/--dir/--iso refusal rules, and the bcdedit/oscdimg argument
    lists. Every bcdedit invocation carries `/store <the scratch store>` — nothing may
    reach the system store — and the launch files open an interactive shell, never run
    a queue or reboot. main.rs shares the PreOS copy -> mount -> inject -> commit WIM
    staging, and writes every payload via `<dest>.tmp` + durable rename, BCD last.
  - `lang.rs`: the message language (#64): `DISK_MANAGE_LANG=ja|en`, else the Windows
    display language; Japanese until `init` (so tests run in Japanese). User-visible text is
    `lang::t("ja", "en")` / `tr!("ja {x}", "en {x}")`; ids, codes and machine formats
    (journals, queues) never go through it. The GUI (gui/src/lang.rs, gui/ui/strings.js `T`)
    uses the same rule and exports the variable to the CLIs it starts.
  - `confirm.rs`, `runlog.rs`: the `--apply` gate (target identity + typed token, `--yes`)
    and the run log.
- `src/win.rs`: every Win32 call (disk/volume IOCTLs, volume bitmap, retrieval pointers,
  SeBackupPrivilege). It is covered only by the VHDX/VMware tests.
- `src/winfs.rs` (partmove binary): `fmove::Fs` on Win32 — BackupRead/BackupWrite (streams,
  security, reparse data), the scan that refuses open files, EFS, hard links and unsupported
  reparse tags, and the volume's free space + cluster size. For `fsconvert --to fat32`:
  `scan_fat` classifies FAT losses (ADS via FindFirstStreamW, non-default ACLs via
  GetNamedSecurityInfoW, links, EFS, compression, sparse, names, >4 GiB); when the
  destination volume is FAT, `copy`/`dir_meta`/`hash` take plain paths (default stream +
  basic attributes only) and `carries` drops links and the journal's drop set.
- `src/fmt.rs` (partmove binary): the fmifs.dll `FormatEx` raw-dylib binding — the format
  engine itself (format.com/diskpart/PowerShell are never shelled out to).
- `src/vss.rs`: the VSS requester (IVssBackupComponents through raw vtables, vssapi.dll via
  raw-dylib): one snapshot set for all volumes, writers involved. `examples/vss_probe.rs` drives
  it on the host.
- `gui/src/update.rs`: the GUI's newer-version check and 「今すぐ更新」 install, Sakura Input's
  update-signing v2 scheme (and its updater's install rules) with disk-manage's names. It fetches
  `releases/latest/download/release-manifest-v2.txt` + `.sig` over WinHTTP (the final URL
  must stay on github.com / *.githubusercontent.com). The manifest is 17 canonical fields in
  a fixed order (identity, trust_epoch, release_sequence, version/tag, source_commit, the
  canonical setup asset name + URL, sha256, size, authenticode, minimum_updater_version,
  expires_unix); the envelope binds its SHA-256 and holds 1-3 `id:r||s` records, ids
  ascending. Each signature is ECDSA P-256 over SHA-256("disk-manage update manifest v2\0"
  || "ecdsa-p256-sha256-p1363\0" || M), verified with CNG against the keyring
  `gui/update-signing/public-keys-v1.txt` (include_bytes!; key id = SHA-256("disk-manage
  update key v1\0" || X || Y); roles active/standby/retired/revoked, epoch, sequence
  window). Only after every signature verifies is a field read; then the epoch, key windows,
  the floor `gui/update-signing/release-sequence.txt` (this build's own sequence) and the
  expiry. Those two files are `-text` in .gitattributes: a CRLF checkout would break them.
  The install exists only in the copy under %ProgramW6432% (setup.iss refuses other install
  dirs): `<app>\update\` inherits Program Files' ACL, so no standard user can plant or swap
  a file there. A copy elsewhere (the zip) only notifies (`Manual::Portable`). In the installed
  copy each verified manifest is also held against `<app>\update\trust-state.txt` (Sakura's
  authorize_manifest: never older than the build, no sequence below the highest seen, the
  same sequence only with the same version + manifest SHA-256, a higher one only with a higher
  version). A record that is from another epoch or below the floor counts as absent, never as
  an error (Sakura #150: a manual install raises the floor past it). `install_update` first
  refuses while anything a new build could disturb is in flight (`update::busy`: this GUI's
  run, any partmove/ssdclone process, another GUI window, the journal, a PreOS status other
  than idle/done, or not being able to tell). `stage` then takes `apply.lock`, fetches and
  authorizes again, and requires `minimum_updater_version` <= this build. It downloads the
  canonical asset (exact size, SHA-256), writes it CREATE_NEW and opens `win::Guard`, a read
  handle sharing read only, so the file cannot be written, renamed or deleted. Size and hash
  are re-read through that handle, and WinVerifyTrust gets that same handle. `authenticode`
  must agree both ways: `required` = 0, `unsigned` = exactly TRUST_E_NOSIGNATURE, anything
  else refuses. `launch` writes `pending.txt` and starts setup `/SILENT /SUPPRESSMSGBOXES
  /NORESTART /RELAUNCH /LOG=...` with the guard still held. The GUI exits; setup.iss's
  RelaunchRequested [Run] entry starts the new GUI, and `update_outcome` (`take_outcome`) tells
  the next GUI whether the version took (log path if not). The release-page URL is built
  from the parsed version, never read from the manifest, and opened via explorer.exe so the
  browser does not inherit the GUI's elevated token. `scripts/update-key.ps1` holds the
  active + standby keys (DPAPI-protected PKCS#8 in `%LOCALAPPDATA%\disk-manage-release\`,
  never in the repo) and signs; it refuses a key, epoch or sequence the keyring does not
  allow and re-verifies against the keyring's point before writing the envelope.
- `src/main.rs` is the partmove CLI. `src/bin/ssdclone.rs` is the ssdclone CLI: it plans each
  partition, snapshots all NTFS volumes in one set (src/vss.rs), copies, and writes the GPT.
- `spec/PartMove.tla` models engine.rs. `tests/pbt.rs` checks the same invariants (JournalSound,
  SourceIntact, MountableIsWhole, Done, termination).
- `spec/PreOS.tla` models the PreOS session (reserve/cancel/rearm/bootsequence/run/power loss/
  media boot). Each queued step — Move or Extend (an allocate queue's Shrink is a
  host-side step before queueing, represented by the done prefix, so the model is
  unchanged) — is abstracted to src/moving/dst (for a resize, "moving" is the
  half-run unbootable state; the model's inner-journal accounting is then
  conservative, since a real resize leaves no MOVING type and no inner). NoOrphanMove is why `preos --cancel`
  refuses while a move is in flight (`preos::cancel_refusal`). SelfArm: each PreOS boot counts
  itself in boots.txt and re-arms its own next boot below `preos::MAX_BOOTS` (`preos_self_arm`;
  NoLoop, SysMoveSelfArm). Without the pin, BugSysMoveNoMedia (no self-arm), BugSysMoveBootLimit
  (MAX_BOOTS losses in a row) and BugSysMoveBootWindow (a loss while WinPE boots) leave a C: move
  needing the WinPE media; Pin (#63): while C: moves, the boot default is the staged entry (first
  in displayorder too), restored when the run ends (PinScoped; SysMoveFallback, SysMoveFallbackDeep).
  It only helps when the image is not on the C: being moved (`preos_stage_wim` places it elsewhere,
  and skips the pin with a warning when it cannot). Unstage (#75): `image.txt` records where the
  image went; after an ok run removes the queue, PreOS deletes the image (`preos_unstage`).
  ImageWhileNeeded: the image stays while a boot is armed/pinned or the queue is unfinished;
  BugUnstageEarly (deleting it when the steps finish, before the result) violates it.
  Hibernation (#99): HiberShutdown (a shut down with fast startup) leaves `hiber`; bootmgr may
  resume that Windows or honour the one-shot (both modelled — which one is not known yet).
  HiberRefuse is the no-write refusal, HiberRefuseOther its other causes (bounded like a
  crash); the pin and a mid-step C: exempt it. NoWriteUnderHiber: PreOS never passes RunStart
  under a hibernated Windows — the exemptions never meet one, since the boot that took them
  passed the check and no Windows has run since. BugNoHiberCheck (HiberCheck = FALSE) breaks it.
- `spec/FileMove.tla` models fmove::move_one under crashes and silently bad copies: NoLoss (each
  file whole on at least one side), NeverRefused, Clean, Completes. BugNoVerify / BugDeleteFirst /
  BugInPlace drop the hash compare, the delete-after-publish order, or the `.dm-partial` name.
- `spec/Alloc.tla` models the alloc::run composite: every step can be cut off after its work but
  before `done` is journaled, so each must accept its own result on redo (resize_step: new length;
  move_step: already at the goal; win::winre_set: the state `reagentc /info` already shows).
- `spec/Recluster.tla` models the recluster step order (per-file moves atomic per FileMove.tla):
  format only after staging, restore only after the format, the stage kept until every file is
  back, and the journal's `done` picking the phase a crash re-enters. NoLoss is the invariant.
  ReclusterDefended keeps the pre-format re-tally while the journal is allowed to lie
  (BugJournalEarly drops both and the format erases P-only files); BugWipeStage drops the
  stage while a file exists only there.
- `spec/NtfsShrink.tla` models the offline NTFS shrink's step order (#13 stage B), the order
  shrinkrun.rs follows. Two file extents share one record
  r, r lives in an MFT extent m, and record 0 (fixed, mirrored in $MFTMirr) maps m. v1 moves
  neither $MFT's first run nor $MFTMirr: the planner refuses an N that would need either.
  $Bitmap's record is cut to the new size in the finish. The new backup boot sector is a
  copy of the primary and its sector lies in a source extent. Crashes can land mid-copy and
  mid-record-write (a torn record is unreadable, never an older valid one). Invariants:
  - NoLoss: every record a rerun acts on is readable, and data is where they say;
  - JournalSound: done = data + runlist + $Bitmap at the destination;
  - MountableIsWhole: an unmasked boot sector means a whole volume ($Bitmap and the
    backup sized like the primary);
  - DoneOK, and Terminates.
  ShrinkSafe's order: journal the plan, retype MOVING and mask both boot sectors. Then per
  extent: copy, build the record image from the record as it is now, journal the image, write
  the record (+ $MFTMirr), move the $Bitmap bits, journal done. Then cut $Bitmap's record
  (journaled image first), the new size in the primary, the backup copied from it, the
  re-walk, unmask backup then primary, and one SET_DRIVE_LAYOUT_EX for length + type. A
  rerun that finds the volume unmasked does only the GPT.
  Each Bug* config drops one part: BugShrinkTypeOnly, BugShrinkNoWal, BugShrinkStaleImage
  (images from the plan's snapshot), BugShrinkNoMirror, BugShrinkBackupEarly,
  BugShrinkBackupStale (backup copied before the new size), BugShrinkDoneEarly.
  ShrinkDefended shows that the re-walk refuses to unhide DoneEarly's stale $Bitmap, and
  checks Settles (done or failed).

## Invariants that must not regress

partmove:
- chunk <= move distance, so re-copying a torn chunk never clobbers uncopied source;
- fsync + durable rename (`MoveFileExW` with `MOVEFILE_WRITE_THROUGH`) of the journal after
  every chunk;
- the journal may live on the same disk as the operation only when its partition is disjoint
  from every byte range the operation writes (PreOS queues on a single-disk machine rely on
  this); the disjointness is verified both when the queue is written and again at PreOS start;
- PreOS writes nothing — no boots.txt, re-arm, log or result — while it finds a hibernated
  Windows or a BitLocker partition windows.txt does not list as checked (#99), except
  while the pin verifiably holds or with the system partition MOVING (spec/PreOS.tla
  NoWriteUnderHiber);
- the type is set to `MOVING` before copying, and start + type are restored in a single
  `IOCTL_DISK_SET_DRIVE_LAYOUT_EX`;
- both boot sectors are unmasked at the destination before that IOCTL: from then on Windows
  may mount the new volume and refuse raw writes into it (#103). The exception is a backup
  that lands on the sector the GPT entry still starts at (a left move by length - 1). It is
  written after the IOCTL, and if the write is refused the new volume is locked and it is
  written again (spec BackupEarly, BugBackupFirst; the PBT mounts the moved volume at once);
- resume checks the journal against the disk GUID, partition GUID, position, length and type.
- a partition `wipe` writes only inside its byte range (the table survives a crash by
  construction); a whole-disk `wipe` is refused on the running Windows' disk
  unconditionally — no flag, not even --force-system/--allow-system-disk, downgrades it;
- `recover` only ever inspects unallocated space — existing partitions' bytes are never
  read — and writes nothing without `--apply --pick`;
- an MBR attribute write (`set-type`/`set-attr --active`) is one sector — LBA 0 for a
  primary's type or any active-flag change, the partition's own EBR for a logical's
  type. The table must re-parse identical before the write, the sector must read back
  byte-exact, and the signature, every partition's position/length and the EBR chain
  must be unchanged after. `--active on` clears the other primaries' boot flags in the
  same write (BIOS boots at most one); the disk running Windows refuses `--active`
  unconditionally — --allow-system-disk never downgrades it;
- `backup` never writes to the source (it opens the disk read-only; a mounted NTFS is
  read through a VSS snapshot taken only after the gate) and writes the image to
  `<file>.tmp`, re-reads + verifies it, then renames durably;
- `restore` verifies the image's full SHA-256 trailer + extent table before any
  target byte is written (a corrupt image refuses with the target untouched), and a
  `--new` restore publishes the GPT entry only after the data verifies (copy's order);
- `schedule` (the task runs as SYSTEM): `add` registers only the installed exe under
  %ProgramW6432%, and refuses a definition `backup` would refuse at run time.
  Everything under `%ProgramData%\disk-manage` that add/run create is born with an
  explicit O:BA, SY/BA-only descriptor. Files are created CREATE_NEW +
  FILE_FLAG_OPEN_REPARSE_POINT. Directories come from CreateDirectoryW with the
  descriptor, or are re-owned through a handle that never follows a reparse point.
  The token's default owner is never relied on: with UAC off an admin's files are
  owned by the user SID. `run` proves the trust chain (root, schedules, logs, run
  log, definition) before it opens the definition. The destination chain (--dir
  and every folder above it, up to the drive root) must be plain folders, no
  junction or mounted folder, that only SY/BA can change. Otherwise a user can
  rename one, swap a junction in, and the SYSTEM image (a C: image holds SAM)
  lands on their volume. `add` creates a new --dir born protected and never
  re-DACLs an existing one. The definition binds --dir to its volume GUID and to
  the hash of a random SY/BA-only key file add leaves there. `run` refuses,
  writing nothing, when the drive letter names another volume or the key is
  missing or different: a user can give their own stick the letter while the
  real one is away, and a volume GUID is public (a byte copy keeps it). The
  volume and key are proved again on the new image `.tmp`'s handle before its
  first byte. `run` re-proves the chain on handles opened without following
  reparse points. Only files that pass `acl_check` are candidates.
  Retention deletes only chain members that match the strict name pattern and
  whose header names the definition's GUIDs, and only after a new full has
  verified and published;

GUI updater:
- no manifest field is used before the envelope binds the exact bytes and every signature in it
  verifies against the compiled-in keyring; a manifest below the build's sequence floor or past
  its expiry is refused; the CLIs make no network requests;
- nothing installs unless the user presses 「今すぐ更新」 in the copy installed under Program
  Files, and never while update::busy finds work in flight; the installer runs only after the
  manifest passed the trust record, its size and SHA-256 matched through the guard handle, and
  WinVerifyTrust on that handle agreed with the signed `authenticode`; the guard is held until
  setup's process exists. Every refusal leaves no installer launched and the staged file deleted;

both tools:
- `--apply` shows the target's identity and needs its token typed (last 4 serial characters, or
  the size) or `--yes`; a non-interactive run without `--yes` is refused. The gate runs before
  any snapshot or write, and every `--apply` run is logged. Test scripts pass `--yes`;
- volume enumeration fails closed: a volume that cannot be queried is an error, not skipped.

ssdclone:
- the source is opened read-only;
- the target must have an empty partition table (not just no volumes) and be a basic disk;
- the target GPT is wiped first, then data, then backup GPT, primary GPT, protective MBR;
- NTFS is read from a VSS snapshot (allocated clusters only), all volumes in one snapshot set with
  the writers involved, auto-recovery off (else FilesNotToSnapshot files vanish from the clone),
  created only after the gate and after the BitLocker checks;
- files the snapshot does not freeze (VSS store files, pagefile, swapfile, hiberfil) are left out
  of the bitmap, and the VSS store and hiberfil are zeroed;
- disk and partition GUIDs are kept as they are; `--grow-c` moves only the partitions after C:
  and rewrites the moved NTFS boot sectors' hidden sectors (and shifts the BitLocker tail fix);
- BitLocker volumes are refused, except with `--decrypt`: then every encrypted volume must be
  unlocked + fully encrypted per `Win32_EncryptableVolume`, and it is copied through its VSS
  snapshot (the decrypted NTFS view) to a plaintext NTFS on the target, with a loud warning.
  The decrypted view ends at the last NTFS cluster; everything past it (FVE metadata area) is
  zeroed on the target — it cannot be read, and a plain target must not get it — and the
  backup boot sector is written from the boot-sector copy (NTFS stores it as a duplicate).

If you change engine.rs semantics, update the TLA+ spec and rerun TLC and the PBTs. If you change
the copy or exclusion logic, rerun the VMware test.

## Commands

```bash
cargo test --release            # ~70 tests; proptest is slow in debug
cargo mutants --file src/gpt.rs --file src/clone.rs     # expect 0 missed; also engine.rs/guid.rs
java -cp ~/tools/tla2tools.jar tlc2.TLC -config spec/Right.cfg spec/PartMove.tla
#   also Left/Big/BigLeft/RightSmallChunk/LeftByLenMinus1; Bug* must FAIL
pwsh -File spec/tlc.ps1 [-Jar <tla2tools.jar>]   # all configs + expected results, as CI runs it
```

Elevated pwsh 7, from the repo root:
```
pwsh -File tests\vhdx-test.ps1 [-CrashTest] [-SectorSize 4096]   # partmove on a 4 GB VHDX (-CrashTest: --crash-after 7, exit 99, resume)
pwsh -File tests\clone-vhdx-test.ps1          # ssdclone test.vhdx -> clone.vhdx, same sector size (run vhdx-test first)
pwsh -File tests\refuse-vhdx-test.ps1         # MBR / 512<->4Kn / dynamic disks refused with --apply, disks unchanged
pwsh -File tests\partops-vhdx-test.ps1        # create -> format -> files+hashes -> delete + ESP/MSR/recovery refusals on a 4 GB VHDX
pwsh -File tests\convert-vhdx-test.ps1        # MBR (primary + 2 logicals) -> GPT -> MBR round trip, hashes+chkdsk, --crash-after mid-write, re-run finishes
pwsh -Command "& tests\vmware\mbr2gpt-test.ps1"   # VMware (~90 min, X:\Virtual Machines\mbr2gpt-test): BIOS/MBR Windows 11 -> convert --allow-system-disk (mbr2gpt) -> VMX firmware efi -> UEFI boot verified; after a change: -Stage payload,convert,uefi on a fresh MBR disk (the build keeps no snapshot)
pwsh -File tests\mbr-attr-vhdx-test.ps1       # MBR set-type (type bytes) + set-attr --active (primary exclusivity) + the refusal matrix
pwsh -File tests\splitmerge-vhdx-test.ps1     # split 2 folders off (open-file refusal, --crash-after 4, resume) -> merge back (--crash-after 2, resume); hashes, ADS, junction, chkdsk
pwsh -File tests\wipe-recover-vhdx-test.ps1   # 2 NTFS parts + files -> delete one -> recover --apply --pick -> hashes+chkdsk; wipe --verify the other + whole-disk wipe
pwsh -File tests\ntfs-map-vhdx-test.ps1 [-SectorSize 4096]   # ntfs-map: ~1000-fragment file, 300 hard links, sparse/compressed/ADS, sparse + compressed files split over extension records -> clean, owned == used clusters, hashes; dirty / HIBR hiberfil -> exit 2; open file, FAT32, C: refused
pwsh -File tests\shrink-vhdx-test.ps1 [-SectorSize 4096]   # ntfs-shrink: packed split files low, fill + free; dry run writes nothing; refusals (journal on the target, open file, FAT32, off-cluster size, C:); --crash-after 3 -> MOVING + masked, resume --crash-after 2, resume; a second shrink; Windows' extend back; chkdsk (first) + ntfs-map + hashes each time
pwsh -File tests\backup-vhdx-test.ps1         # backup --compress/raw -> image-info --verify -> restore --new/--part + NTFS extend, corrupt-image refusal; disk-0 dry run only
pwsh -File tests\backup-incr-vhdx-test.ps1    # full -> incr1 -> incr2 chain restores, mid-chain corrupt/missing refusals, wrong-partition --base refusal
pwsh -Command "& tests\vmware\schedule-test.ps1"   # VMware (~60 min, X:\Virtual Machines\preos-test): scheduled backups — Program Files exe gate, SYSTEM task, ACL refusals, full/incr/retention, restore, remove
pwsh -Command "& tests\vmware\preos-test.ps1 -Stage payload,hiber"   # VMware PreOS (same VM); stages queue-run,crash,bootlimit,cancel,calloc,cmove,cfall,cshrink,mpreos,spreos,bde,bdemove,bdec,diag,hiber — every one after a change to what PreOS does at start. hiber (#99) uses fake HIBR images: the VM's firmware has no S4, so a real fast-startup shut down only runs where it has
pwsh -Command "& tests\vmware\boot-test.ps1 -Stage payload,clone,boot"   # ~30 min; full build: no -Stage
```
The VMware test needs the Windows 11 eval ISO at `X:\Download\win11eval\` and VMware Workstation
15.5.7 (`C:\Program Files (x86)\VMware\VMware Workstation`, WHP mode). The guest's COM1 output
lands in `<Dir>\serial-clone.log` and `serial-boot.log`, and is echoed to stdout as `guest | ...`.
Tee stdout into `testenv/` (gitignored).

## Gotchas

- `python` on PATH is the WindowsApps stub. Script with `pwsh` (PS 7). `tests/vmware/guest.ps1`
  runs inside the VM under Windows PowerShell 5.1 and must stay 5.1-compatible.
- A guest .ps1 must be pure ASCII: PS 5.1 reads a BOM-less script as ANSI, so a UTF-8 em
  dash decodes to a smart quote that can silently close a string — the whole file then
  fails to parse and not one line runs (COM1 goes quiet after the delegating parent's
  last line). `schedule-test.ps1`'s payload throws on non-ASCII bytes for this reason.
- `diskpart /s` needs an absolute script path. Write it to `$env:TEMP` and run it via pwsh.
- PowerShell names are case-insensitive and some collide with aliases (`R` = Invoke-History,
  `rd` = Remove-Item). Don't name helpers like that.
- Bash heredocs and sed mangle backslashes (`\\.\`, `\v`). Write .ps1 files with the Write/Edit
  tools.
- `pwsh -File script -Stage a,b` passes one string. Use `pwsh -Command "& script -Stage a,b"`.
- Release and guest binaries are built with `RUSTFLAGS=-C target-feature=+crt-static`, because a
  fresh Windows has no VC++ runtime.
- A raw disk transfer must be whole sectors: a 4Kn disk fails a 512-byte read with Win32 error
  87. `Disk::read_at` widens a partial-sector read to its covering sectors (#104); writes are
  never widened, so size write buffers from `sector_size()`. Run `vhdx-test.ps1 -SectorSize 4096`
  after touching a raw read or write.
- Tests pick free drive letters from `[IO.DriveInfo]::GetDrives()`, not `Test-Path`: a drive
  that is not ready (an empty card-reader slot, a stale mapping) holds its letter while
  `Test-Path` calls it free, and diskpart's `assign letter=` then fails. VHDX volumes detached
  with their letters have left such stale letters until a reboot, so take the test's letters
  off before the final detach (convert-vhdx-test's `Remove-TestLetters`).
- After a crashed VHDX is detached and attached, Windows sometimes leaves its partitions offline
  with no letters. `Set-Partition -IsOffline $false` answers Not Supported; attaching once more
  brings them up (convert-vhdx-test's `Restore-OnlineParts`).

## Release

Installer (local): `winget install JRSoftware.InnoSetup` (6.6+), build both crates with `--release`, then
`pwsh -File scripts\build-installer.ps1` -> `installer\out\disk-manage-vX.Y.Z-setup.exe`. `installer\setup.iss`
restricts the install dir to Program Files (the elevated GUI runs the CLIs from its folder), refuses
to install/uninstall while partmove/ssdclone run, and under `/RELAUNCH` (the GUI's 「今すぐ更新」) starts
the new GUI when done; uninstall removes `{app}\update`.

There is no CI (GitHub Actions were retired, #59); both steps run locally.

Before merging: `pwsh -File scripts\check.ps1` — `cargo test --release`, `cargo clippy -D warnings`
(the code base is clippy-clean; keep it so), the same two for gui\, and `spec\tlc.ps1`. Paste its
summary into the PR.

Release: bump `version` in Cargo.toml, gui\Cargo.toml, gui\tauri.conf.json (and the two lockfiles)
and the number in gui\update-signing\release-sequence.txt (+1), and merge to main, then `pwsh -File scripts\release.ps1 -Publish -Notes notes.md`. It builds
`origin/main` in a clean temp worktree: check.ps1, both crates with the static CRT
(`RUSTFLAGS=-C target-feature=+crt-static`), rejects exes that import the VC++ runtime (the GUI may
import the Universal CRT, which Windows 10/11 ship), zips `partmove.exe`, `ssdclone.exe`,
`disk-manage-gui.exe`, README.md, README.en.md and docs/recovery*.md as
`disk-manage-vX.Y.Z-windows-x64.zip` (folder inside named the same), builds the installer
`disk-manage-vX.Y.Z-setup.exe`, writes `SHA256SUMS.txt` (zip, installer
and the three exes) and the update manifest (`release-manifest-v2.txt` + `.sig`: the
sequence from `gui/update-signing/release-sequence.txt`, expiry now + 180 days, signed with
the active key and verified against the keyring). With `-Publish` it refuses unless the
sequence is above the newest published manifest's, tags the commit (annotated, the notes as
its message), creates the GitHub release `vX.Y.Z (実験版)` as a draft, checks every asset is
up, then publishes it as **Latest** — a stable release, since the GUI reads
`releases/latest` (Sakura Input's transport; the title still says 実験版 and the README keeps
its v0.x warnings). Without `-Publish` it only builds. A release bump therefore touches
release-sequence.txt too (+1, never reused, even for a withdrawn release). The signing keys
live only on the release machine; back both up with `update-key.ps1 -Export [-Standby]`.
Rotate by adding a key to the keyring (dual-sign while both are pinned), never by replacing
one; a lost or compromised key means a new trust epoch in a GUI users install by hand.
A release that goes 180 days without a successor leaves the GUI saying it cannot verify.

## Style

- Comments are sparse and explain *why* (crash-safety, Win32 quirks), not *what*.
- Error strings are lowercase English.
- README is Japanese; code, comments and this file are English. `README.en.md` is the full
  English translation of `README.md` — update it together with `README.md`. `docs/recovery.md` /
  `docs/recovery.en.md` are the what-to-do-when-it-stops guide (same content in both): update them
  when a user-facing behaviour they describe changes (resume, journal paths, PreOS states,
  supported environments).
- Commit only when asked.
