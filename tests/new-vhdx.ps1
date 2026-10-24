# Create an empty, detached VHDX with a chosen logical sector size through virtdisk.dll
# CreateVirtualDisk (CREATE_VIRTUAL_DISK_PARAMETERS version 2). diskpart cannot set the sector size
# and New-VHD needs Hyper-V, which Windows Home lacks. -SectorSize 4096 makes a 4Kn disk.
# Attach it afterwards with diskpart (select vdisk file=..., attach vdisk).
param(
    [Parameter(Mandatory)] [string]$Path,
    [Parameter(Mandatory)] [int64]$SizeMB,
    [ValidateSet(512, 4096)] [int]$SectorSize = 4096
)
$ErrorActionPreference = 'Stop'
if (-not ('DiskManageTest.VirtDisk' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;

namespace DiskManageTest {
public static class VirtDisk {
    [StructLayout(LayoutKind.Sequential)]
    struct VirtualStorageType { public uint DeviceId; public Guid VendorId; }

    // CREATE_VIRTUAL_DISK_PARAMETERS (virtdisk.h) with the Version2 member. The union holds
    // ULONGLONGs and pointers, so it starts at offset 8; the rest (parent/source storage types,
    // ResiliencyGuid, and the larger Version3/4 members) stays zero.
    [StructLayout(LayoutKind.Explicit, Size = 256)]
    struct CreateParams {
        [FieldOffset(0)] public int Version;
        [FieldOffset(8)] public Guid UniqueId;
        [FieldOffset(24)] public ulong MaximumSize;
        [FieldOffset(32)] public uint BlockSizeInBytes;
        [FieldOffset(36)] public uint SectorSizeInBytes;
        [FieldOffset(40)] public uint PhysicalSectorSizeInBytes;
        [FieldOffset(48)] public IntPtr ParentPath;
        [FieldOffset(56)] public IntPtr SourcePath;
        [FieldOffset(64)] public int OpenFlags;
    }

    [DllImport("virtdisk.dll", CharSet = CharSet.Unicode)]
    static extern int CreateVirtualDisk(ref VirtualStorageType type, string path, int accessMask, IntPtr securityDescriptor,
        int flags, uint providerSpecificFlags, ref CreateParams parameters, IntPtr overlapped, out IntPtr handle);

    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr handle);

    public static void Create(string path, ulong bytes, uint sectorSize) {
        // VIRTUAL_STORAGE_TYPE_DEVICE_VHDX, VIRTUAL_STORAGE_TYPE_VENDOR_MICROSOFT
        var type = new VirtualStorageType { DeviceId = 3, VendorId = new Guid("ec984aec-a0f9-47e9-901f-71415a66345b") };
        var p = new CreateParams {
            Version = 2, UniqueId = Guid.NewGuid(), MaximumSize = bytes,
            SectorSizeInBytes = sectorSize, PhysicalSectorSizeInBytes = 4096,
        };
        IntPtr h;
        // version 2 requires VIRTUAL_DISK_ACCESS_NONE; CREATE_VIRTUAL_DISK_FLAG_NONE = expandable
        int rc = CreateVirtualDisk(ref type, path, 0, IntPtr.Zero, 0, 0, ref p, IntPtr.Zero, out h);
        if (rc != 0) throw new Win32Exception(rc, "CreateVirtualDisk " + path);
        CloseHandle(h);
    }
}
}
'@
}
if (Test-Path $Path) { throw "$Path exists" }
[DiskManageTest.VirtDisk]::Create($Path, [uint64]$SizeMB * 1MB, $SectorSize)
