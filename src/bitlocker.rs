//! BitLocker detection and what ssdclone tells the user when it meets an encrypted volume.

/// OEM ID in the boot sector of a BitLocker volume (Windows 7 and later; also Vista's).
pub const FVE_SIGNATURE: &[u8; 8] = b"-FVE-FS-";

/// True if `boot` (a partition's first sector, read from the disk) is a BitLocker volume header.
pub fn is_encrypted(boot: &[u8]) -> bool {
    boot.get(3..11) == Some(FVE_SIGNATURE)
}

/// A BitLocker-encrypted source partition.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Encrypted {
    /// 1-based GPT entry number, as ssdclone prints it
    pub partition: u32,
    /// what manage-bde takes: "C:", a mount folder, or a volume GUID path with a trailing backslash
    pub volume: String,
}

/// The refusal for a disk with BitLocker volumes: how to decrypt, clone and re-encrypt.
pub fn refusal(parts: &[Encrypted], src: u32, dst: u32) -> String {
    let list = parts.iter().map(|p| format!("#{} ({})", p.partition, p.volume)).collect::<Vec<_>>().join(", ");
    let each = |cmd: &str| parts.iter().map(|p| format!("       manage-bde {cmd} {}", p.volume)).collect::<Vec<_>>();
    let (s, are) = if parts.len() == 1 { ("", "is") } else { ("s", "are") };
    let mut m = vec![
        format!("partition{s} {list} {are} BitLocker-encrypted, and ssdclone does not copy encrypted volumes"),
        "(it reads NTFS through a VSS snapshot; a raw copy of a running encrypted volume would be torn).".into(),
        "To clone this disk:".into(),
        "  1. check the state of every volume:".into(),
        "       manage-bde -status".into(),
        "  2. back up the recovery key and keep it somewhere other than this disk".into(),
        "     (Device encryption with a Microsoft account also keeps it at https://aka.ms/myrecoverykey):".into(),
    ];
    m.extend(each("-protectors -get"));
    m.extend([
        "  3. turn BitLocker off and wait until manage-bde -status shows \"Fully Decrypted\"".into(),
        "     (it runs in the background and can take hours; Settings > Device encryption > Off does the same):".into(),
    ]);
    m.extend(each("-off"));
    m.extend([
        "  4. clone:".into(),
        format!("       ssdclone clone {src} {dst} --apply"),
        "  5. boot from the new disk, turn BitLocker back on and back up the new recovery key".into(),
        "     (Settings > Device encryption > On does the same):".into(),
    ]);
    m.extend(each("-on").into_iter().map(|l| l + " -RecoveryPassword"));
    m.push("     The old disk stays decrypted: wipe it or re-encrypt it before you reuse or dispose of it.".into());
    m.join("\n")
}
