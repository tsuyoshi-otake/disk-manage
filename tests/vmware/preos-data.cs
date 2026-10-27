// Test data for tests\vmware\preos-test.ps1 (writes it) and preos-guest.ps1
// (checks it); C# 5 so Windows PowerShell 5.1's Add-Type compiles it too.
// Every 512-byte sector of dataNN.bin is "dmtag dataNN off <offset>\n" followed
// by xorshift bytes seeded from (file, offset): content anyone can recompute,
// and a damaged sector's header names the file offset its bytes came from.
using System;
using System.Collections.Generic;
using System.IO;

public static class PreosData {
    const int Sector = 512;
    const int HeaderLen = 28;

    static void Fill(byte[] b, int len, int file, long fileOff) {
        for (int s = 0; s < len; s += Sector) {
            long off = fileOff + s;
            string h = string.Format("dmtag data{0:D2} off {1:D10}\n", file, off);
            for (int k = 0; k < HeaderLen; k++) b[s + k] = (byte)h[k];
            ulong x = ((ulong)file << 40) ^ (ulong)off ^ 0x9E3779B97F4A7C15UL;
            for (int k = HeaderLen; k < Sector; k++) {
                x ^= x << 13; x ^= x >> 7; x ^= x << 17;
                b[s + k] = (byte)x;
            }
        }
    }

    public static byte[] Make(int file, int len) {
        var b = new byte[len];
        Fill(b, len, file, 0);
        return b;
    }

    static string Header(byte[] b, int at) {
        var c = new char[HeaderLen - 1];
        for (int k = 0; k < c.Length; k++) {
            byte v = b[at + k];
            c[k] = v >= 32 && v < 127 ? (char)v : '?';
        }
        return new string(c);
    }

    // Runs of sectors that differ from what the file should hold, each with the
    // header found in its first and last bad sector.
    public static List<string> Check(string path, int file) {
        var r = new List<string>();
        var got = new byte[1 << 20];
        var want = new byte[1 << 20];
        long runFrom = -1, runTo = 0;
        string first = null, last = null;
        using (var f = File.OpenRead(path)) {
            for (long at = 0; ; at += got.Length) {
                int n = 0, k;
                while (n < got.Length && (k = f.Read(got, n, got.Length - n)) > 0) n += k;
                n -= n % Sector;
                Fill(want, n, file, at);
                for (int s = 0; s < n; s += Sector) {
                    bool bad = false;
                    for (int i = s; i < s + Sector; i++) if (got[i] != want[i]) { bad = true; break; }
                    long off = at + s;
                    if (bad) {
                        if (runFrom < 0) { runFrom = off; first = Header(got, s); }
                        runTo = off + Sector; last = Header(got, s);
                    } else if (runFrom >= 0) {
                        r.Add(string.Format("{0}..{1} ({2} sectors): first holds '{3}', last '{4}'", runFrom, runTo, (runTo - runFrom) / Sector, first, last));
                        runFrom = -1;
                    }
                }
                if (n < got.Length) break;
            }
        }
        if (runFrom >= 0) r.Add(string.Format("{0}..{1} ({2} sectors): first holds '{3}', last '{4}'", runFrom, runTo, (runTo - runFrom) / Sector, first, last));
        return r;
    }
}
