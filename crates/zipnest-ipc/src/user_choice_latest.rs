//! The `UserChoiceLatest` hash used by Windows 11 24H2 and later.
//!
//! Since Windows 11 24H2, Explorer can record the user's default handler in a
//! second, undocumented store next to the classic `UserChoice` key:
//!
//! ```text
//! HKCU\...\Explorer\FileExts\.<ext>\UserChoiceLatest
//!     Hash    REG_SZ   the value this module computes
//!     ProgId  REG_SZ   the handler
//!     ProgId\          a subkey whose `ProgId` value is the same handler; the
//!         ProgId       key's own last-write time is an input to the hash
//! ```
//!
//! Whether Explorer reads that store is a per-user switch:
//! `HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\SystemProtectedUserData\<SID>\
//! AnyoneRead\AppDefaults : HashVersion` (1 = only `UserChoiceLatest` counts).
//! A missing value means the classic key is still authoritative.
//!
//! The hash itself is a token encoding of a canonical string followed by MD5
//! and two mixing passes. The canonical fields — extension, user SID, ProgId,
//! the `ProgId` subkey's FILETIME truncated to whole milliseconds, a
//! machine-specific "copyright" salt string, and `SQMClient\MachineId` — are
//! concatenated in a machine-class-dependent order and ASCII-lowercased.
//!
//! The token tables and mixing constants are adapted from
//! `cssxn/UserChoiceLatestHash` (MIT, Copyright (c) 2026 cssxn), via the
//! `ComoEstaisAmigos/PS-SFTA` fork that validated them against Windows 11
//! 25H2/26H2. They are embedded as `user_choice_latest_tables.bin`; the salt
//! strings are **read from the running machine's own shell DLLs**, never
//! shipped.
//!
//! Because this is an undocumented format, writing is gated three ways:
//! the `HashVersion` ceiling (v1 only), a canary that recomputes real
//! `UserChoiceLatest` entries Windows already wrote on this machine, and a
//! post-write query of what the shell actually resolves. When any of them
//! cannot vouch for the result, the caller reports failure instead of
//! pretending the default changed.

use std::sync::OnceLock;

/// One millisecond in `FILETIME` units (100 ns ticks). The hash covers the
/// `ProgId` subkey's write time truncated to whole milliseconds.
const TICKS_PER_MILLISECOND: u64 = 10_000;

/// The only `HashVersion` this module knows how to encode.
pub const SUPPORTED_SCHEME_VERSION: u32 = 1;

/// GUID that ends each machine class's salt string. The string itself (a
/// "Copyright (C) ..." notice) is read from the shell DLLs at runtime.
const SALT_GUIDS: [&str; 3] = [
    "{3822B7CA-C2F4-4889-B8CC-4CE39A8FB81C}",
    "{D185E0A1-E265-4724-AA21-3A17B038D72E}",
    "{97B6BCF4-C367-4577-95BE-73BD3053A5E0}",
];

/// Field order per machine class. Fields: 0 assoc, 1 sid, 2 progid,
/// 3 timestamp hex, 4 salt, 5 machine id.
const FIELD_ORDER: [[usize; 6]; 3] = [
    [4, 0, 3, 5, 2, 1],
    [4, 3, 0, 1, 5, 2],
    [1, 3, 4, 0, 5, 2],
];

/// What should happen with the new store for one claim.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LatestPlan {
    /// The store must carry the choice here: the classic key may be ignored.
    WriteRequired,
    /// Writing is safe and verified, but the classic key is authoritative, so
    /// a failure to write this one must not turn a working claim into an error.
    Write,
    /// Do not write it; the reason is reported if the claim later fails.
    Skip(String),
}

// ---------------------------------------------------------------------------
// Canonical input
// ---------------------------------------------------------------------------

/// The machine class is the last UTF-16 unit of `MachineId` modulo 3 — the
/// character code, not the digit (e.g. `'8'` = 56  2).
pub fn machine_class(machine_id: &str) -> usize {
    let last = machine_id.encode_utf16().last().unwrap_or(0) as u32;
    (last % 3) as usize
}

/// `FILETIME` ticks rounded down to whole milliseconds, as two lowercase hex
/// dwords: `{high:08x}{low:08x}`.
pub fn timestamp_hex(ticks: u64) -> String {
    let ticks = ticks - (ticks % TICKS_PER_MILLISECOND);
    format!(
        "{:08x}{:08x}",
        (ticks >> 32) as u32,
        (ticks & 0xFFFF_FFFF) as u32
    )
}

/// The canonical hash input for machine class `machine_class(machine_id)`.
pub fn canonical_input(
    assoc: &str,
    sid: &str,
    prog_id: &str,
    timestamp: &str,
    salt: &str,
    machine_id: &str,
) -> String {
    let fields = [assoc, sid, prog_id, timestamp, salt, machine_id];
    FIELD_ORDER[machine_class(machine_id)]
        .iter()
        .map(|&index| fields[index])
        .collect()
}

/// Lowercase ASCII letters only, exactly like the OS applies to the canonical
/// input; non-ASCII units pass through untouched.
fn ascii_lower(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else {
                c
            }
        })
        .collect()
}

/// Compute the `UserChoiceLatest` value for a canonical input string.
pub fn compute_hash(canonical: &str) -> String {
    hash_from_packed(&encode_managed(&ascii_lower(canonical)))
}

/// The classic `UserChoice` hash is the same MD5 + two mixes applied to the
/// UTF-16 base string (terminator included) instead of the token stream.
/// `base_info` must already be lowercased, as Windows compares it.
pub fn legacy_hash(base_info: &str) -> String {
    let mut units: Vec<u16> = base_info.encode_utf16().collect();
    units.push(0);
    if mix_count(units.len() * 2) < 2 {
        return String::new();
    }
    hash_from_packed(&units)
}

/// Compute the new-store hash for one association whose `ProgId` subkey was
/// written at `ticks`. Reads (and caches) `MachineId` and the class salt.
#[cfg(windows)]
pub fn hash_for(assoc: &str, sid: &str, prog_id: &str, ticks: u64) -> Result<String, String> {
    let machine_id = machine_id().ok_or_else(|| {
        "SQMClient MachineId not found; UserChoiceLatest cannot be computed".to_string()
    })?;
    let salt = salt_for_class(machine_class(&machine_id)).ok_or_else(|| {
        format!(
            "the association salt for machine class {} was not found in the shell DLLs",
            machine_class(&machine_id)
        )
    })?;
    Ok(compute_with(
        assoc,
        sid,
        prog_id,
        &machine_id,
        &salt,
        ticks,
    ))
}

#[cfg(windows)]
fn compute_with(
    assoc: &str,
    sid: &str,
    prog_id: &str,
    machine_id: &str,
    salt: &str,
    ticks: u64,
) -> String {
    compute_hash(&canonical_input(
        assoc,
        sid,
        prog_id,
        &timestamp_hex(ticks),
        salt,
        machine_id,
    ))
}

// ---------------------------------------------------------------------------
// Token encoder and mixing (ported from cssxn/UserChoiceLatestHash)
// ---------------------------------------------------------------------------

const SEEN_MOD: u64 = 0x2803;
const SENTINEL: u64 = 0xFBFF_FFFF_FFFF_FFFF;
const TOK_A: u64 = 0xFE00_0000_0000_0000;
const TOK_B: u64 = 0xFE00_8000_0000_0000;
const TOK_C: u64 = 0xFF00_0000_0000_0000;
const TOK_D: u64 = 0xFE00_7DFF_FFFF_FFFF;
const TOK_E: u64 = 0xFE00_801F_7FFF_FFFF;

const SEED_A: [u32; 4] = [0x69FB_0000, 0x79F8_A395, 0x3CE8_EC25, 0x10FA_9605];
const SEED_B: [u32; 4] = [0x12CE_B96D, 0x2B89_0000, 0x5B9F_0000, 0x2C7C_6901];

/// The six lookup tables, embedded as the exact byte stream the reference
/// decoder reads: each chunk is a little-endian u32 length followed by bytes.
static TABLE_BYTES: &[u8] = include_bytes!("user_choice_latest_tables.bin");

struct Tables {
    byte_class: &'static [u8],
    token_region: &'static [u8],
    fallback: &'static [u8],
    bit_width: &'static [u8],
    short_rewind: &'static [u8],
    long_rewind: &'static [u8],
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        fn chunk<'a>(src: &'a [u8], pos: &mut usize) -> &'a [u8] {
            let len = u32::from_le_bytes(src[*pos..*pos + 4].try_into().expect("table header"))
                as usize;
            *pos += 4;
            let out = &src[*pos..*pos + len];
            *pos += len;
            out
        }
        let mut pos = 0;
        let parsed = Tables {
            byte_class: chunk(TABLE_BYTES, &mut pos),
            token_region: chunk(TABLE_BYTES, &mut pos),
            fallback: chunk(TABLE_BYTES, &mut pos),
            bit_width: chunk(TABLE_BYTES, &mut pos),
            short_rewind: chunk(TABLE_BYTES, &mut pos),
            long_rewind: chunk(TABLE_BYTES, &mut pos),
        };
        assert_eq!(pos, TABLE_BYTES.len(), "embedded hash tables are corrupt");
        parsed
    })
}

#[derive(Clone)]
struct State {
    entries: Vec<u64>,
    seen: [u64; 161],
    last: u64,
    repeat: u32,
    total_units: u32,
}

impl State {
    fn new() -> Self {
        Self {
            entries: vec![0],
            seen: [0; 161],
            last: SENTINEL,
            repeat: 0,
            total_units: 0,
        }
    }

    fn count(&self) -> u64 {
        self.entries.len() as u64
    }
}

fn seen_index(value: u64) -> usize {
    (value % SEEN_MOD) as usize
}

fn test_seen(state: &State, value: u64) -> bool {
    let index = seen_index(value);
    state.seen[index >> 6] & (1u64 << (index & 63)) != 0
}

fn mark_seen(state: &mut State, value: u64) {
    let index = seen_index(value);
    state.seen[index >> 6] |= 1u64 << (index & 63);
}

fn push(state: &mut State, value: u64) {
    state.entries.push(value);
}

fn find_previous(state: &State, value: u64) -> Option<u64> {
    if !test_seen(state, value) || state.count() == 0 {
        return None;
    }
    let count = state.count();
    let start = count.saturating_sub(0x400);
    let mut index = count - 1;
    loop {
        if state.entries[index as usize] == value {
            return Some(count - index);
        }
        if index == start {
            break;
        }
        index -= 1;
    }
    None
}

fn class_from_word(word: u16) -> usize {
    let tables = tables();
    let high = (word >> 8) as u8;
    if high != 0 {
        tables.byte_class[high as usize].wrapping_add(8) as usize
    } else {
        tables.byte_class[(word & 0xFF) as usize] as usize
    }
}

/// First-pass token search: a token is accepted only if every probed unit stays
/// under that position's bit width and the token fits before `end`.
fn build_token(input: &[u16], cursor: usize, end: usize) -> Option<(u64, u8, u8)> {
    if cursor >= end {
        return None;
    }
    let tables = tables();
    let mut code = tables.token_region[class_from_word(input[cursor]) + 256] as usize;
    let mut token_len = tables.token_region[code] as usize;
    if cursor + token_len > end {
        return None;
    }
    let mut table_base = 168 * code;
    loop {
        if token_len == 0 {
            break;
        }
        let mut probe_at = 0usize;
        let mut probe = cursor;
        let mut exhausted = false;
        while (input[probe] as u64) < 1u64.wrapping_shl(tables.bit_width[table_base + probe_at] as u32)
        {
            probe_at += 1;
            probe += 1;
            if probe_at >= token_len {
                exhausted = true;
                break;
            }
        }
        if exhausted {
            break;
        }
        code += 1;
        table_base = 168 * code;
        token_len = tables.token_region[code] as usize;
        if token_len > end - cursor {
            break;
        }
    }
    let mut token = ((code as u8) as u64) << 56;
    let mut shift: i32 = 56;
    for index in 0..token_len {
        shift -= tables.bit_width[table_base + index] as i32;
        token |= (input[cursor + index] as u64).wrapping_shl(shift as u32);
    }
    Some((token, code as u8, token_len as u8))
}

/// Second-pass token search: the remaining length picks a fallback code, and a
/// failed probe advances to a longer code until one fits.
fn build_token_second(input: &[u16], cursor: usize, end: usize) -> Option<(u64, u8, u8)> {
    if cursor >= end {
        return None;
    }
    let tables = tables();
    let remain = end - cursor;
    let mut code = tables.token_region[class_from_word(input[cursor]) + 256] as usize;
    let mut token_len = tables.token_region[code] as usize;
    if token_len > remain {
        code = tables.fallback[remain] as usize;
        token_len = tables.token_region[code] as usize;
    }
    let mut table_base = 168 * code;
    'retry: loop {
        let mut probe_at = 0usize;
        if token_len != 0 {
            let mut probe = cursor;
            while probe < end {
                if (input[probe] as u64)
                    >= 1u64.wrapping_shl(tables.bit_width[table_base + probe_at] as u32)
                {
                    code += 1;
                    table_base = 168 * code;
                    token_len = tables.token_region[code] as usize;
                    if token_len <= remain {
                        continue 'retry;
                    }
                    break;
                }
                probe_at += 1;
                probe += 1;
                if probe_at >= token_len {
                    break;
                }
            }
        }
        break;
    }
    let mut token = ((code as u8) as u64) << 56;
    let mut shift: i32 = 56;
    for index in 0..token_len {
        if cursor + index >= end {
            break;
        }
        shift -= tables.bit_width[table_base + index] as i32;
        token |= (input[cursor + index] as u64).wrapping_shl(shift as u32);
    }
    Some((token, code as u8, token_len as u8))
}

/// Emit a run of repeated tokens as a back-reference and rewind the cursor.
/// `false` means the repeated token is outside the window; the caller then
/// emits the token itself.
fn try_flush_repeat(state: &mut State, cursor: &mut usize, token: u64, kind: u8) -> bool {
    let Some(distance) = find_previous(state, state.last) else {
        return false;
    };
    let tables = tables();
    let rep1 = state.repeat - 1;
    let entry = if distance >= 0x800 {
        let packed = (token >> 17) | ((rep1 as u64) << 48) | TOK_A;
        mark_seen(state, packed);
        push(state, packed);
        state.last
    } else {
        let distance_bits =
            ((distance as u16).wrapping_sub(1) as u32 & 0x3FF) | (rep1 << 11);
        (token >> 27) | ((distance_bits as u64) << 37) | TOK_B
    };
    mark_seen(state, entry);
    push(state, entry);
    state.last = SENTINEL;
    state.repeat = 0;
    *cursor -= if distance >= 0x800 {
        tables.long_rewind[kind as usize] as usize
    } else {
        tables.short_rewind[kind as usize] as usize
    };
    true
}

fn emit_first(
    state: &mut State,
    cursor: &mut usize,
    end: usize,
    input: &[u16],
    token: u64,
    kind: u8,
) {
    if token == state.last && state.repeat < 0xFF {
        state.repeat += 1;
        return;
    }
    if state.repeat != 0 {
        if try_flush_repeat(state, cursor, token, kind) {
            return;
        }
    } else if let Some(distance) = find_previous(state, token) {
        if *cursor < end {
            let tables = tables();
            let next_kind = tables.token_region[class_from_word(input[*cursor]) + 256] as usize;
            let entry = if distance >= 0x800 {
                token
            } else {
                (token >> 18) | ((distance - 1) << 46) | TOK_C
            };
            mark_seen(state, entry);
            push(state, entry);
            if distance < 0x800 {
                *cursor -= tables.short_rewind[next_kind + 256] as usize;
            }
            state.last = token;
            return;
        }
    }
    mark_seen(state, token);
    push(state, token);
    state.last = token;
}

fn emit_second(state: &mut State, cursor: &mut usize, token: u64, kind: u8) {
    if token == state.last && state.repeat < 0xFF {
        state.repeat += 1;
        return;
    }
    if state.repeat != 0 && try_flush_repeat(state, cursor, token, kind) {
        return;
    }
    mark_seen(state, token);
    push(state, token);
    state.last = token;
}

fn flush_second(state: &mut State) {
    if state.repeat == 0 {
        return;
    }
    let entry = if state.last == SENTINEL {
        ((state.repeat as u64) << 48) | TOK_D
    } else if let Some(distance) = find_previous(state, state.last) {
        if distance != 0 {
            let distance_bits =
                ((distance as u16).wrapping_sub(1) as u32 & 0x3FF) | ((state.repeat - 1) << 11);
            ((distance_bits as u64) << 37) | TOK_E
        } else {
            let run = ((state.repeat as u64) << 48) | TOK_D;
            mark_seen(state, run);
            push(state, run);
            state.last
        }
    } else {
        let run = ((state.repeat as u64) << 48) | TOK_D;
        mark_seen(state, run);
        push(state, run);
        state.last
    };
    mark_seen(state, entry);
    push(state, entry);
    state.repeat = 0;
    state.last = SENTINEL;
}

/// The first pass consumes roughly half the input (weighted by a fraction of
/// the length); the second pass encodes everything that is left.
fn first_pass(state: &mut State, input: &[u16]) -> usize {
    let n = input.len();
    let mut cursor = 0usize;
    let mut consumed = 0usize;
    let mut result = (2_249_744_775u64 * n as u64) >> 32;
    let mut quota = (result + (((n as u64) - result) >> 1)) >> 7;
    while (quota as u32) > 1 {
        let limit = quota as u32 - 1;
        let mut processed = 0u32;
        while processed < limit {
            let Some((token, kind, len)) = build_token(input, cursor, n) else {
                break;
            };
            consumed += len as usize;
            cursor += len as usize;
            emit_first(state, &mut cursor, n, input, token, kind);
            processed += 1;
        }
        let remaining = (n - cursor) as u64;
        result = (2_249_744_775u64 * remaining) >> 32;
        let remaining_u32 = remaining as u32;
        quota = (result as u32)
            .wrapping_add((remaining_u32.wrapping_sub(result as u32)) >> 1)
            .wrapping_shr(7) as u64;
    }
    consumed
}

fn second_pass(state: &mut State, input: &[u16], start: usize) {
    let end = input.len();
    let mut cursor = start;
    while cursor < end {
        let Some((token, kind, len)) = build_token_second(input, cursor, end) else {
            break;
        };
        state.total_units = state.total_units.wrapping_add(len as u32);
        cursor += len as usize;
        emit_second(state, &mut cursor, token, kind);
    }
    flush_second(state);
}

fn encode_managed(lowered: &str) -> Vec<u16> {
    let input: Vec<u16> = lowered.encode_utf16().collect();
    let mut state = State::new();
    let consumed = first_pass(&mut state, &input);
    second_pass(&mut state, &input, consumed);

    let header = (state.total_units as u64) | (state.count() << 32);
    state.entries[0] = header;

    let mut packed = Vec::new();
    for value in &state.entries {
        for shift in (0..64).step_by(16) {
            let part = (value >> shift) as u16;
            if part != 0 {
                packed.push(part);
            }
        }
    }
    packed.push(0);
    packed
}

fn mix_count(byte_len: usize) -> usize {
    let dword_len = byte_len >> 2;
    if byte_len & 4 == 0 {
        dword_len
    } else {
        dword_len - 1
    }
}

fn hash_from_packed(packed: &[u16]) -> String {
    let mut bytes = Vec::with_capacity(packed.len() * 2);
    for unit in packed {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }

    let digest = crate::user_choice::md5(&bytes);
    let mut md5_words = [0u32; 4];
    for (index, word) in md5_words.iter_mut().enumerate() {
        *word = u32::from_le_bytes([
            digest[index * 4],
            digest[index * 4 + 1],
            digest[index * 4 + 2],
            digest[index * 4 + 3],
        ]);
    }

    let count = mix_count(bytes.len());
    let dword_len = packed.len().div_ceil(2);
    let mut dwords = Vec::with_capacity(dword_len);
    for index in 0..dword_len {
        let low = packed[index * 2] as u32;
        let high = packed.get(index * 2 + 1).copied().unwrap_or(0) as u32;
        dwords.push(low | (high << 16));
    }

    let mut pair_a = [0u32; 2];
    let mut pair_b = [0u32; 2];
    if count >= 2 {
        pair_a = mix_a(&dwords, count, &md5_words, &SEED_A);
        pair_b = mix_b(&dwords, count, &md5_words, &SEED_B);
    }

    let mut out = [0u8; 8];
    out[..4].copy_from_slice(&(pair_a[0] ^ pair_b[0]).to_le_bytes());
    out[4..].copy_from_slice(&(pair_a[1] ^ pair_b[1]).to_le_bytes());
    crate::user_choice::base64(&out)
}

fn mix_a(p: &[u32], count: usize, md5: &[u32; 4], seed: &[u32; 4]) -> [u32; 2] {
    let md0 = md5[0] | 1;
    let md1 = (md5[1] | 1).wrapping_add(0x13DB_0000);
    let mut sum = 0u32;
    let mut acc = 0u32;
    let mut index = 0usize;
    let mut loops = ((count as u32).wrapping_sub(2) >> 1).wrapping_add(1);
    let multiplier = md0.wrapping_add(seed[0]);
    while loops != 0 {
        loops = loops.wrapping_sub(1);
        acc = acc.wrapping_add(p[index]);
        let x = acc;
        let high = x >> 16;
        index += 2;
        let t = x.wrapping_mul(multiplier).wrapping_sub(high.wrapping_mul(seed[3]));
        let ss = t
            .wrapping_mul(seed[1])
            .wrapping_add((t >> 16).wrapping_mul(0x689B_6B9F));
        let part1 = ss
            .wrapping_mul(0xEA97_0001)
            .wrapping_sub((ss >> 16).wrapping_mul(0x3C10_1569));
        let w = p[index - 1].wrapping_add(part1);
        let t2 = w
            .wrapping_mul(md1)
            .wrapping_sub((w >> 16).wrapping_mul(seed[2]));
        let temp = t2
            .wrapping_mul(0x59C3_AF2D)
            .wrapping_sub((t2 >> 16).wrapping_mul(0x2232_E0F1));
        acc = (temp >> 16)
            .wrapping_mul(0x35BD_1EC9)
            .wrapping_add(temp.wrapping_mul(0x1EC9_0001));
        sum = sum.wrapping_add(part1.wrapping_add(acc));
    }
    [acc, sum]
}

fn mix_b(p: &[u32], count: usize, md5: &[u32; 4], seed: &[u32; 4]) -> [u32; 2] {
    let md1 = md5[1] | 1;
    let md0 = md5[0] | 1;
    let mut sum = 0u32;
    let mut acc = 0u32;
    let mut index = 0usize;
    let mut loops = ((count as u32).wrapping_sub(2) >> 1).wrapping_add(1);
    while loops != 0 {
        loops = loops.wrapping_sub(1);
        let x = p[index].wrapping_add(acc);
        index += 2;
        let t = x.wrapping_mul(md0);
        let a = t
            .wrapping_mul(0xB111_0000)
            .wrapping_sub((t >> 16).wrapping_mul(0x3067_4EEF));
        let b = a.wrapping_mul(seed[2]);
        let c = b.wrapping_sub((a >> 16).wrapping_mul(0x78F7_A461));
        let c = (c >> 16)
            .wrapping_mul(seed[0])
            .wrapping_sub((a >> 16).wrapping_mul(0x164D_0000))
            .wrapping_sub(b.wrapping_mul(0x4693_0000));
        let d = (c >> 16)
            .wrapping_mul(0x257E_1D83)
            .wrapping_add(c.wrapping_mul(0x1D83_0000));
        let e = p[index - 1].wrapping_add(d);
        let f = e.wrapping_mul(md1);
        let g = f
            .wrapping_mul(0x16F5_0000)
            .wrapping_sub((f >> 16).wrapping_mul(0x5D8B_E90B));
        let h = (g >> 16).wrapping_mul(seed[3]);
        let ii = g.wrapping_mul(0x6901_0000).wrapping_add(h);
        let j = ii.wrapping_mul(seed[1]);
        let k = (0u32.wrapping_sub(h))
            .wrapping_sub(g.wrapping_mul(0x6901_0000))
            >> 16;
        let m = k.wrapping_mul(0x7C93_2B89).wrapping_sub(j);
        let mut nn = k
            .wrapping_mul(0xF231_0000)
            .wrapping_sub((m >> 16).wrapping_mul(0x405B_6097));
        nn = nn.wrapping_add(j.wrapping_mul(0x6097_0000));
        acc = nn;
        sum = sum.wrapping_add(d.wrapping_add(acc));
    }
    [acc, sum]
}

// ---------------------------------------------------------------------------
// Machine environment: HashVersion, MachineId, salts, canary
// ---------------------------------------------------------------------------

#[cfg(windows)]
const FILE_EXTS_ROOT: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts";

/// The user's `HashVersion` switch. 0/absent = the classic key is
/// authoritative; >1 = a scheme this module does not implement.
#[cfg(windows)]
pub fn scheme_version(sid: &str) -> u32 {
    let path = format!(
        "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\SystemProtectedUserData\\{sid}\\AnyoneRead\\AppDefaults"
    );
    win32::read_dword(win32::HKEY_LOCAL_MACHINE, &path, "HashVersion").unwrap_or(0)
}

#[cfg(not(windows))]
pub fn scheme_version(_sid: &str) -> u32 {
    0
}

/// `HKLM\SOFTWARE\Microsoft\SQMClient : MachineId`, without the braces.
#[cfg(windows)]
pub fn machine_id() -> Option<String> {
    win32::read_sz(
        win32::HKEY_LOCAL_MACHINE,
        "SOFTWARE\\Microsoft\\SQMClient",
        "MachineId",
    )
    .map(|raw| raw.trim_matches(|c| c == '{' || c == '}').to_string())
    .filter(|value| !value.is_empty())
}

#[cfg(not(windows))]
pub fn machine_id() -> Option<String> {
    None
}

#[cfg(windows)]
fn salt_for_class(class: usize) -> Option<String> {
    static SALTS: OnceLock<[Option<String>; 3]> = OnceLock::new();
    SALTS.get_or_init(load_salts)[class].clone()
}

/// Read the three "Copyright (C) ... {GUID}" salt strings out of the shell
/// DLLs. They are Microsoft's own data; nothing is shipped in the repository.
#[cfg(windows)]
fn load_salts() -> [Option<String>; 3] {
    let mut found: [Option<String>; 3] = [None, None, None];
    let windir = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    for dll in ["windows.storage.dll", "shell32.dll"] {
        let path = std::path::Path::new(&windir).join("System32").join(dll);
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        for (class, guid) in SALT_GUIDS.iter().enumerate() {
            if found[class].is_none() {
                found[class] = extract_salt(&bytes, guid);
            }
        }
        if found.iter().all(Option::is_some) {
            break;
        }
    }
    found
}

/// A UTF-16LE blob: the GUID's preceding NUL starts the string, the following
/// NUL ends it. Case-insensitive, like the reference implementation.
fn extract_salt(bytes: &[u8], guid: &str) -> Option<String> {
    let haystack: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u16::from_le_bytes(*pair))
        .collect();
    let needle: Vec<u16> = guid.encode_utf16().collect();
    let position = haystack
        .windows(needle.len())
        .position(|window| ascii_case_eq(window, &needle))?;
    let start = haystack[..position].iter().rposition(|&unit| unit == 0)? + 1;
    let end = position + haystack[position..].iter().position(|&unit| unit == 0)?;
    if end <= start {
        return None;
    }
    Some(String::from_utf16_lossy(&haystack[start..end]))
}

/// ASCII-only case-insensitive slice comparison (UTF-16 units from a DLL).
fn ascii_case_eq(left: &[u16], right: &[u16]) -> bool {
    fn lower(unit: u16) -> u16 {
        if (b'A' as u16..=b'Z' as u16).contains(&unit) {
            unit | 0x20
        } else {
            unit
        }
    }
    left.len() == right.len()
        && left.iter().zip(right).all(|(&a, &b)| lower(a) == lower(b))
}

/// What recomputing the machine's own `UserChoiceLatest` entries proved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Canary {
    /// This association's stored hash reproduced exactly.
    Ok(String),
    /// The entries exist but none reproduced: the algorithm has moved on.
    Mismatch(usize),
    /// There is nothing to check against yet.
    NoEntries,
}

/// Recompute `UserChoiceLatest` hashes Windows itself wrote, using the
/// `ProgId` subkey timestamps those entries carry.
///
/// Cached for the process: the machine's own entries do not change while the
/// user is clicking through Settings, and the scan is the expensive part of a
/// claim (one hash per entry, hundreds of entries on a real machine).
#[cfg(windows)]
pub fn canary(sid: &str, machine_id: &str) -> Canary {
    static CACHE: OnceLock<Canary> = OnceLock::new();
    CACHE.get_or_init(|| scan_canary(sid, machine_id)).clone()
}

#[cfg(windows)]
fn scan_canary(sid: &str, machine_id: &str) -> Canary {
    let salt = salt_for_class(machine_class(machine_id));
    let mut tested = 0usize;
    for assoc in win32::enum_subkeys(win32::HKEY_CURRENT_USER, FILE_EXTS_ROOT) {
        let latest = format!("{FILE_EXTS_ROOT}\\{assoc}\\UserChoiceLatest");
        let prog_key = format!("{latest}\\ProgId");
        let (Some(stored), Some(prog), Some(ticks)) = (
            win32::read_sz(win32::HKEY_CURRENT_USER, &latest, "Hash"),
            win32::read_sz(win32::HKEY_CURRENT_USER, &prog_key, "ProgId"),
            win32::last_write(win32::HKEY_CURRENT_USER, &prog_key),
        ) else {
            continue;
        };
        tested += 1;
        if let Some(salt) = salt.as_deref() {
            let computed = compute_with(&assoc, sid, &prog, machine_id, salt, ticks);
            if computed == stored {
                return Canary::Ok(assoc);
            }
        }
    }
    if tested == 0 {
        Canary::NoEntries
    } else {
        Canary::Mismatch(tested)
    }
}

#[cfg(not(windows))]
pub fn canary(_sid: &str, _machine_id: &str) -> Canary {
    Canary::NoEntries
}

/// Decide whether writing `UserChoiceLatest` is safe on this machine.
#[cfg(windows)]
pub fn plan(sid: &str) -> LatestPlan {
    let scheme = scheme_version(sid);
    if scheme > SUPPORTED_SCHEME_VERSION {
        return LatestPlan::Skip(format!(
            "Windows reports UserChoiceLatest hash scheme v{scheme} and only v{SUPPORTED_SCHEME_VERSION} is implemented"
        ));
    }
    let Some(machine_id) = machine_id() else {
        return LatestPlan::Skip("SQMClient MachineId not found".to_string());
    };
    if salt_for_class(machine_class(&machine_id)).is_none() {
        return LatestPlan::Skip(
            "the association salt was not found in the shell DLLs".to_string(),
        );
    }
    match canary(sid, &machine_id) {
        Canary::Ok(_) => {
            if scheme >= 1 {
                LatestPlan::WriteRequired
            } else {
                LatestPlan::Write
            }
        }
        Canary::NoEntries if scheme >= 1 => LatestPlan::WriteRequired,
        Canary::NoEntries => LatestPlan::Skip(
            "no existing UserChoiceLatest entry to validate the algorithm against".to_string(),
        ),
        Canary::Mismatch(tested) => LatestPlan::Skip(format!(
            "none of {tested} existing UserChoiceLatest hashes can be reproduced; Windows may have rotated the scheme"
        )),
    }
}

#[cfg(not(windows))]
pub fn plan(_sid: &str) -> LatestPlan {
    LatestPlan::Skip("the new store is Windows-only".to_string())
}

// ---------------------------------------------------------------------------
// Win32 reads (HKLM values, HKCU enumeration, key write times)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod win32 {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;

    pub type Handle = isize;
    pub const HKEY_CURRENT_USER: Handle = 0x8000_0001u32 as Handle;
    pub const HKEY_LOCAL_MACHINE: Handle = 0x8000_0002u32 as Handle;
    const KEY_READ: u32 = 0x0002_0019;
    const REG_SZ: u32 = 1;
    const REG_DWORD: u32 = 4;
    const NO_MORE_ITEMS: i32 = 259;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            key: Handle,
            sub: *const u16,
            options: u32,
            access: u32,
            out: *mut Handle,
        ) -> i32;
        fn RegQueryValueExW(
            key: Handle,
            name: *const u16,
            reserved: *mut u32,
            kind: *mut u32,
            data: *mut u8,
            len: *mut u32,
        ) -> i32;
        fn RegQueryInfoKeyW(
            key: Handle,
            class: *mut u16,
            class_len: *mut u32,
            reserved: *mut u32,
            subkeys: *mut u32,
            max_subkey: *mut u32,
            max_class: *mut u32,
            values: *mut u32,
            max_value: *mut u32,
            max_data: *mut u32,
            security: *mut u32,
            last_write: *mut FileTime,
        ) -> i32;
        fn RegEnumKeyExW(
            key: Handle,
            index: u32,
            name: *mut u16,
            name_len: *mut u32,
            reserved: *mut u32,
            class: *mut u16,
            class_len: *mut u32,
            last_write: *mut FileTime,
        ) -> i32;
        fn RegCloseKey(key: Handle) -> i32;
    }

    #[derive(Clone, Copy, Default)]
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    fn wide(text: &str) -> Vec<u16> {
        OsStr::new(text)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    fn open(root: Handle, path: &str) -> Option<Handle> {
        let path = wide(path);
        let mut handle: Handle = 0;
        let rc = unsafe { RegOpenKeyExW(root, path.as_ptr(), 0, KEY_READ, &mut handle) };
        (rc == 0).then_some(handle)
    }

    pub fn read_sz(root: Handle, path: &str, name: &str) -> Option<String> {
        let handle = open(root, path)?;
        let name_w = wide(name);
        let mut kind = 0u32;
        let mut len = 0u32;
        let rc = unsafe {
            RegQueryValueExW(
                handle,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                std::ptr::null_mut(),
                &mut len,
            )
        };
        if rc != 0 || len == 0 || kind != REG_SZ {
            unsafe { RegCloseKey(handle) };
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let rc = unsafe {
            RegQueryValueExW(
                handle,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                buf.as_mut_ptr(),
                &mut len,
            )
        };
        unsafe { RegCloseKey(handle) };
        if rc != 0 {
            return None;
        }
        let units: Vec<u16> = buf
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        Some(
            String::from_utf16_lossy(&units)
                .trim_end_matches('\0')
                .to_string(),
        )
    }

    pub fn read_dword(root: Handle, path: &str, name: &str) -> Option<u32> {
        let handle = open(root, path)?;
        let name_w = wide(name);
        let mut kind = 0u32;
        let mut value = 0u32;
        let mut len = 4u32;
        let rc = unsafe {
            RegQueryValueExW(
                handle,
                name_w.as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                &mut value as *mut u32 as *mut u8,
                &mut len,
            )
        };
        unsafe { RegCloseKey(handle) };
        (rc == 0 && kind == REG_DWORD).then_some(value)
    }

    pub fn last_write(root: Handle, path: &str) -> Option<u64> {
        let handle = open(root, path)?;
        let mut time = FileTime::default();
        let rc = unsafe {
            RegQueryInfoKeyW(
                handle,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut time,
            )
        };
        unsafe { RegCloseKey(handle) };
        (rc == 0).then_some(((time.high as u64) << 32) | time.low as u64)
    }

    pub fn enum_subkeys(root: Handle, path: &str) -> Vec<String> {
        let Some(handle) = open(root, path) else {
            return Vec::new();
        };
        let mut names = Vec::new();
        let mut index = 0u32;
        loop {
            let mut buffer = [0u16; 512];
            let mut len = buffer.len() as u32;
            let rc = unsafe {
                RegEnumKeyExW(
                    handle,
                    index,
                    buffer.as_mut_ptr(),
                    &mut len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc == NO_MORE_ITEMS {
                break;
            }
            if rc != 0 {
                break;
            }
            names.push(String::from_utf16_lossy(&buffer[..len as usize]));
            index += 1;
        }
        unsafe { RegCloseKey(handle) };
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The canonical sample published with the reference implementation, with
    /// its expected output. It pins the tokenizer and both mixing passes: one
    /// wrong table byte or constant and this stops matching.
    const SAMPLE_CANONICAL: &str = "copyright (c) microsoft. all rights reserved {3822b7ca-c2f4-4889-b8cc-4ce39a8fb81c}.pdd01dcb06ea49f32a0b4deb148-0249-44c4-a8d3-5409e822c599msedgepdfs-1-5-21-673349297-2269585490-1023937497-500";

    #[test]
    fn the_official_sample_hash_matches() {
        assert_eq!(compute_hash(SAMPLE_CANONICAL), "JOBZ2dl4dKM=");
    }

    /// The same sample, rebuilt field by field through the public canonical
    /// constructor. This is what pins the class-0 field order:
    /// salt, assoc, timestamp, machine id, ProgId, SID.
    #[test]
    fn the_sample_canonical_input_is_built_in_class_order() {
        let built = canonical_input(
            ".pdd",
            "s-1-5-21-673349297-2269585490-1023937497-500",
            "msedgepdf",
            "01dcb06ea49f32a0",
            "copyright (c) microsoft. all rights reserved {3822b7ca-c2f4-4889-b8cc-4ce39a8fb81c}",
            "b4deb148-0249-44c4-a8d3-5409e822c599",
        );
        assert_eq!(built, SAMPLE_CANONICAL);
        assert_eq!(compute_hash(&built), "JOBZ2dl4dKM=");
    }

    /// Uppercase ASCII is folded before encoding, exactly like the OS; a
    /// non-ASCII unit must not be touched.
    #[test]
    fn only_ascii_letters_are_lowercased() {
        assert_eq!(ascii_lower("ABC.ŻÓŁz"), "abc.ŻÓŁz");
        assert_eq!(
            compute_hash(&SAMPLE_CANONICAL.to_ascii_uppercase()),
            compute_hash(SAMPLE_CANONICAL)
        );
    }

    #[test]
    fn the_machine_class_uses_the_last_character_code() {
        assert_eq!(machine_class("0CA026CF-3890-41DF-8E04-FBFC5C264548"), 2); // '8' = 56
        assert_eq!(machine_class("AAAA-7"), 1); // '7' = 55
        assert_eq!(machine_class("x-9"), 0); // '9' = 57
    }

    #[test]
    fn timestamps_are_rounded_to_whole_milliseconds() {
        // A whole-millisecond FILETIME, and the low/high dword rendering.
        let base = 134_361_285_656_160_000u64; // divisible by 10_000
        assert_eq!(base % TICKS_PER_MILLISECOND, 0);
        let render = |ticks: u64| {
            format!("{:08x}{:08x}", (ticks >> 32) as u32, ticks as u32)
        };
        assert_eq!(timestamp_hex(base), render(base));
        // The remainder inside the millisecond is discarded.
        assert_eq!(timestamp_hex(base + 9_999), render(base));
        // One millisecond later is a different value.
        let next = base + TICKS_PER_MILLISECOND;
        assert_eq!(timestamp_hex(next), render(next));
        assert_ne!(timestamp_hex(next), render(base));
    }

    #[test]
    fn salts_are_extracted_between_nuls_from_utf16() {
        let guid = "{3822B7CA-C2F4-4889-B8CC-4CE39A8FB81C}";
        let mut units: Vec<u16> = Vec::new();
        units.extend("junk".encode_utf16());
        units.push(0);
        let salt = format!("Copyright (C) Microsoft, all rights reserved {guid}");
        units.extend(salt.encode_utf16());
        units.push(0);
        units.extend("trailing".encode_utf16());
        let bytes: Vec<u8> = units.iter().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(extract_salt(&bytes, guid).as_deref(), Some(salt.as_str()));
        // Lowercase GUIDs match too.
        assert!(extract_salt(&bytes, &guid.to_ascii_lowercase()).is_some());
        // A GUID that is not there is not a salt.
        assert!(extract_salt(&bytes, "{00000000-0000-0000-0000-000000000000}").is_none());
    }

    /// The engine's legacy path must reproduce the very same hashes the
    /// classic implementation (and Windows itself) produce. This cross-checks
    /// the tokenizer's mixing routines independently of the new sample.
    #[test]
    fn the_legacy_path_reproduces_windows_own_user_choice_hashes() {
        let sid = "S-1-5-21-809284386-3299115467-351109592-1001";
        let vectors: [(&str, &str, u64, &str); 8] = [
            (".rar", "ZipNest.rar", 134354812990243832, "yXYOmFcUxLA="),
            (
                ".txt",
                "AppX4ztfk9wxr86nxmzzq47px0nh0e58b8fw",
                134317135878324965,
                "W4DsQxgS4TA=",
            ),
            (".pdf", "MSEdgePDF", 134317135877907781, "hFJhl0czRo8="),
            (".html", "MSEdgeHTM", 134317135877354929, "zTiO6DMeZBg="),
            (
                ".png",
                "AppX43hnxtbyyps62jhe9sqpdzxn1790zetc",
                134317135877939186,
                "IImvzCOOYKU=",
            ),
            (
                ".jpg",
                "AppX43hnxtbyyps62jhe9sqpdzxn1790zetc",
                134317135877446368,
                "E3Cvj9UIqyA=",
            ),
            (
                ".mp4",
                "AppXqj98qxeaynz6dv4459ayz6bnqxbyaqcs",
                134354244290092476,
                "ytxHYmWMxGw=",
            ),
            (".zip", "ZipNest.zip", 134361285656161523, "m16qsyUKBjw="),
        ];
        for (ext, prog_id, ticks, expected) in vectors {
            const TICKS_PER_MINUTE: u64 = 60 * 10_000_000;
            let minute = ticks / TICKS_PER_MINUTE * TICKS_PER_MINUTE;
            let base = format!(
                "{ext}{sid}{prog_id}{:08x}{:08x}{}",
                (minute >> 32) as u32,
                (minute & 0xFFFF_FFFF) as u32,
                crate::user_choice::USER_EXPERIENCE
            )
            .to_lowercase();
            assert_eq!(
                legacy_hash(&base),
                expected,
                "legacy engine mismatch for {ext}"
            );
            assert_eq!(
                legacy_hash(&base),
                crate::user_choice::user_choice_hash(ext, sid, prog_id, ticks),
                "the two engines disagree for {ext}"
            );
        }
    }

    /// Live self-check on this machine: reported, never asserted, because the
    /// fast-ring build used for development writes `UserChoiceLatest` records
    /// with a scheme this v1 engine legitimately cannot reproduce while the
    /// classic key is still authoritative there.
    #[cfg(windows)]
    #[test]
    #[ignore = "reads the live registry and shell DLLs; run by hand"]
    fn live_canary_and_plan_report_what_this_machine_uses() {
        let sid = crate::user_choice::current_sid().expect("a user SID");
        println!("  HashVersion: {}", scheme_version(&sid));
        println!("  MachineId:   {:?}", machine_id());
        let mid = machine_id().expect("machine id");
        println!("  canary:      {:?}", canary(&sid, &mid));
        println!("  plan:        {:?}", plan(&sid));
        println!(
            "  .zip now:    {:?}",
            crate::user_choice::effective_prog_id(".zip")
        );
    }
}