# vendor/userchoicelatest

Provenance for the Windows 11 `UserChoiceLatest` hash engine that ZipNest
carries, so the MIT notice travels with the source and the installer payload.

- `LICENSE.txt` — the MIT notice of the reference implementations.
- The lookup tables live in
  `crates/zipnest-ipc/src/user_choice_latest_tables.bin` (44,376 bytes, the
  exact decoded byte stream the reference tables ship as a gzip+base64 blob).
- The engine is a Rust port of the C# implementation in the
  `ComoEstaisAmigos/PS-SFTA` fork, itself adapted from
  `cssxn/UserChoiceLatestHash`. The salt strings the hash needs are **not**
  vendored: they are read from the running machine's shell DLLs.

`packaging/emit-portable.ps1` copies this notice into the payload as
`licenses\userchoicelatest.txt`.