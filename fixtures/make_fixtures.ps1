$ErrorActionPreference = "Stop"
$7z = "C:\Program Files\7-Zip\7z.exe"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path
Remove-Item (Join-Path $here "*.zip"), (Join-Path $here "*.7z") -Force -ErrorAction SilentlyContinue
$tmp = Join-Path $env:TEMP "zipnest-fx"
Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory $tmp | Out-Null
$utf8 = New-Object System.Text.UTF8Encoding($false)
[IO.File]::WriteAllText((Join-Path $tmp "a.txt"), "hello zipnest`nline2", $utf8)
New-Item -ItemType Directory (Join-Path $tmp "sub") | Out-Null
[IO.File]::WriteAllText((Join-Path $tmp "sub\b.txt"), "nested content", $utf8)
# c.txt: padding file so big.zip-ish streams exist (kept in plain set for size tests)
$lines = @("padding header")
1..500 | ForEach-Object { $lines += "padding line $_" }
[IO.File]::WriteAllText((Join-Path $tmp "c.txt"), ($lines -join "`n"), $utf8)

Push-Location $tmp
& $7z a -tzip -y (Join-Path $here "plain.zip") a.txt sub c.txt | Out-Null
if ($LASTEXITCODE -ne 0) { throw "plain.zip failed" }
& $7z a -tzip -y (Join-Path $here "nested.zip") a.txt sub c.txt | Out-Null
if ($LASTEXITCODE -ne 0) { throw "nested.zip failed" }
& $7z a -tzip -y -psecret "-mem=AES256" (Join-Path $here "enc.zip") a.txt | Out-Null
if ($LASTEXITCODE -ne 0) { throw "enc.zip failed" }
& $7z a -t7z -y -psecret -mhe=on (Join-Path $here "enc.7z") a.txt | Out-Null
if ($LASTEXITCODE -ne 0) { throw "enc.7z failed" }
& $7z a -tzip -y (Join-Path $here "corrupt.zip") a.txt | Out-Null
if ($LASTEXITCODE -ne 0) { throw "corrupt.zip failed" }
Pop-Location

# corrupt: wipe local-file-header signature AND EOCD signature so no
# recognizable structure remains (7z can otherwise self-recover from either)
$bytes = [IO.File]::ReadAllBytes((Join-Path $here "corrupt.zip"))
for ($i = 0; $i -lt 4; $i++) { $bytes[$i] = 0 }                      # PK\x03\x04
for ($i = $bytes.Length - 22; $i -lt $bytes.Length - 18; $i++) { $bytes[$i] = 0 }  # PK\x05\x06
[IO.File]::WriteAllBytes((Join-Path $here "corrupt.zip"), $bytes)

# udf-only.iso: a *pure* UDF filesystem with no ISO9660 fallback, so the only
# way to list it is through the Udf handler (7-Zip's Iso handler answers "Is not
# archive" for it). That is the regression guard for `.iso` routing: Windows
# install discs are UDF with a near-empty ISO9660 stub, and opening them with
# the Iso handler showed one folder instead of the payload. Built with Windows'
# own IMAPI2 writer (FileSystemsToCreate = 4 = IMAPI_FS_UDF) so no external tool
# is required. Regenerate only if the fixture is lost: the committed copy is
# the reference. NOTE: `fixtures\udf-only.iso` is marked binary in
# `.gitattributes`; without that, autocrlf would rewrite 0x0D 0x0A inside the
# image and break it.
if (-not ("ZnFx.ImageStreamSaver" -as [type])) {
  Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.Runtime.InteropServices;
using System.Runtime.InteropServices.ComTypes;

namespace ZnFx {
  public static class ImageStreamSaver {
    public static long Save(object imageStream, string path) {
      var s = (IStream)imageStream;
      using var fs = new FileStream(path, FileMode.Create, FileAccess.Write);
      var buf = new byte[1 << 16];
      long total = 0;
      s.Seek(0, 0, IntPtr.Zero);
      while (true) {
        IntPtr pcb = Marshal.AllocHGlobal(4);
        int n;
        try { Marshal.WriteInt32(pcb, 0); s.Read(buf, buf.Length, pcb); n = Marshal.ReadInt32(pcb); }
        finally { Marshal.FreeHGlobal(pcb); }
        if (n <= 0) break;
        fs.Write(buf, 0, n);
        total += n;
      }
      return total;
    }
  }
}
'@
}
$udfSrc = Join-Path $env:TEMP ("zipnest-udf-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $udfSrc | Out-Null
try {
  [IO.File]::WriteAllText((Join-Path $udfSrc "udf-marker.txt"), "hello from the udf layer", $utf8)
  New-Item -ItemType Directory (Join-Path $udfSrc "sub") | Out-Null
  [IO.File]::WriteAllText((Join-Path $udfSrc "sub\nested.bin"), ("Z" * 300), $utf8)
  $fsi = New-Object -ComObject IMAPI2FS.MsftFileSystemImage
  $fsi.FileSystemsToCreate = 4   # IMAPI_FS_UDF only
  $fsi.VolumeName = "UDFTEST"
  $fsi.Root.AddTree($udfSrc, $false)
  $result = $fsi.CreateResultImage()
  [void][ZnFx.ImageStreamSaver]::Save($result.ImageStream, (Join-Path $here "udf-only.iso"))
} finally { Remove-Item $udfSrc -Recurse -Force -ErrorAction SilentlyContinue }

Write-Host "fixtures ok"
