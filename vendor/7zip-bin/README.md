# vendor/7zip-bin — the shipped 7z.dll

`7z.dll` here is the **unmodified** official 7-Zip engine the app loads at runtime
(LGPL compliance: the project ships the untouched binary and never links it
statically; see `crates/archive-core/src/dll.rs`).

It lives in the repo so that the installer payload can be produced from a clean
checkout. Before v0.4.11 the only copy was inside the gitignored
`dist-portable\`, which meant anyone but the original maintainer could not build
an installer at all (`packaging\installer.nsi` reads every file from there).

| | |
| --- | --- |
| File | `7z.dll` |
| Version | 7-Zip 26.06 (x64), 2026-11-06 |
| SHA256 | `500DB9EB17F3C21B729BA41DD02ECFE1823DA05028C7E4BA129084CC74CC364E` |
| Size | 1897984 bytes |
| Architecture | x64 |
| License text shipped as | `licenses\7zip.txt` (from `vendor\7zip-sdk\LICENSE`) |

Provenance: taken from the official `7z2606-x64.exe` distribution
(`https://github.com/ip7z/7zip/releases/tag/26.06`) and copied byte for byte.
The 26.06 minimum is deliberate: 7-Zip before 26.06 is affected by
CVE-2026-125742 (heap out-of-bounds write in the CAB LZX decoder).

Replacing it: drop the new `7z.dll` in here, update the hash table above and the
`licenses\7zip.txt` copy, then re-run `packaging\emit-portable.ps1`. Users may
also replace the DLL next to the installed exe themselves — the app probes the
file at runtime and reports the real load error when it does not fit.
