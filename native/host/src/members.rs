//! Server members and roles, read from Phoenix's client state for
//! `header.rs`.
//!
//! Phoenix keeps its servers in a hash map in the client state that gateway
//! dispatches are applied to (`events::store`): `HashMap<GuildId, Guild>`,
//! whose `Guild` starts with the server's properties (its ID and owner),
//! holds the members Phoenix has loaded as an index map of user ID to
//! `Member` (with the member's role IDs), and the server's roles behind an
//! `Arc` as `HashMap<RoleId, Role>`. Both maps hash a `u64` key with one
//! function: `(key ^ seed) * K`, the high and low halves of the product
//! XORed, `K` a global.
//!
//! Dispatches are applied on another thread than the UI's, so every read
//! here goes through `memory::read`, which fails instead of faulting on
//! memory freed meanwhile, and everything read is checked for sense.
//!
//! Where each part is differs between builds, so it is read from code:
//! the member update the `GUILD_MEMBER_UPDATE` handler makes (the server's
//! bucket, its members and roles, a member's role IDs), the member lookup it
//! calls (the size of an entry and where its key is), the role ranking it
//! calls (the size of a role bucket), the serializers of `Role` and
//! `GuildProperties` (where their fields are), and the merge into the map
//! of channel to server (where that map is), which gives messages loaded
//! from history, which carry no server, theirs. From 2.0.101652 the server
//! lookup and the merge go through a map's entry function, which hashes
//! inline with the same multiplier's global (see [`map_entry`]). 2.0.101989
//! hashes the maps' keys with a copy of the hash taking the seed by value
//! ([`VALUE_HASH`]), whose multiplier's global is not the ID hash's: the
//! merge calls it, so the multiplier is read from it. 2.0.102128 inlines the
//! member lookup into the member update (see [`inlined_member_lookup`]).

use crate::{code, sites::Site, tweaks::Tweak};
use iced_x86::{Code, Instruction, Mnemonic, OpKind, Register};
use protoncord_hook::{Image, Pattern, memory};
use std::{
    collections::{HashMap, HashSet},
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

pub(crate) const TWEAK: Tweak = Tweak {
    title: "Server roles",
    sites: &["member_update", "role_serializer", "guild_serializer", "id_hash", "channel_servers"],
    find,
    check,
    install,
};

/// `mov rax,[rdx]; xor rax,[rcx]; mov rcx,[rip+K]; mul qword [rcx];
/// xor rax,rdx; ret`: the hash of a `u64` key.
pub(crate) const ID_HASH: Pattern = Pattern::new("48 8B 02 48 33 01 48 8B 0D ?? ?? ?? ?? 48 F7 21 48 31 D0 C3");

/// `mov rax,rcx; xor rax,[rdx]; mov rcx,[rip+K]; mul qword [rcx];
/// xor rax,rdx; ret`: the same hash given the seed itself, not the hasher
/// (2.0.101989). Its `K` is at the same place as [`ID_HASH`]'s.
pub(crate) const VALUE_HASH: Pattern = Pattern::new("48 89 C8 48 33 02 48 8B 0D ?? ?? ?? ?? 48 F7 21 48 31 D0 C3");

/// Where a role's fields are, in the role (after its key in the bucket).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct RoleFields {
    id: usize,
    name: usize,
    color: usize,
    position: usize,
    permissions: usize,
    hoist: usize,
    managed: usize,
    mentionable: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Layout {
    /// The servers' hash table in the client state.
    guilds: usize,
    /// A server's bucket: its ID, then its `Guild`.
    guild_bucket: usize,
    /// Back from the end of a server's bucket: its members and the `Arc`
    /// of its roles.
    members: usize,
    roles: usize,
    /// A member entry's size and where its user ID is in it.
    member_entry: usize,
    member_key: usize,
    /// The member's role IDs: a pointer, then a length.
    member_roles: usize,
    /// A role's bucket: its ID, then the `Role`.
    role_bucket: usize,
    role: RoleFields,
    /// In the `Guild`: its ID and owner.
    guild_id: usize,
    owner: usize,
    /// In the `Guild`: what `protoncord.channels` tells of a server.
    properties: Properties,
    /// The global holding the address of the hash's multiplier.
    multiplier: usize,
    /// The client state's map of channel to server, and its bucket size.
    channels: usize,
    channels_bucket: usize,
}

/// Where a server's properties are, in its `Guild`, from the serializer of
/// `GuildProperties`: the name is an `Arc<str>`, the texts `Option<String>`
/// (`-1` for none), the tier and verification level bytes, and the boost
/// count an `Option<u32>`. All but the name may be missing from a build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Properties {
    name: usize,
    icon: Option<usize>,
    description: Option<usize>,
    vanity_url_code: Option<usize>,
    premium_tier: Option<usize>,
    premium_subscription_count: Option<usize>,
    verification_level: Option<usize>,
}

impl Properties {
    fn read(fields: &HashMap<String, usize>) -> Result<Self, String> {
        let get = |name: &str| fields.get(name).copied();
        Ok(Self {
            name: get("name").ok_or("the server's properties have no name")?,
            icon: get("icon"),
            description: get("description"),
            vanity_url_code: get("vanity_url_code"),
            premium_tier: get("premium_tier"),
            premium_subscription_count: get("premium_subscription_count"),
            verification_level: get("verification_level"),
        })
    }
}

const NO_PROPERTIES: Properties = Properties {
    name: 0,
    icon: None,
    description: None,
    vanity_url_code: None,
    premium_tier: None,
    premium_subscription_count: None,
    verification_level: None,
};

static LAYOUT: OnceLock<Layout> = OnceLock::new();

// ---------------------------------------------------------------------------
// Finding

fn find(image: &Image) -> Vec<Site> {
    let (roles, guilds) = find_serializers(image);
    let (hash, channels) = find_hash_and_channel_servers(image);
    vec![find_member_update(image), roles, guilds, hash, channels]
}

fn check(image: &Image, sites: &[usize]) -> Result<(), String> {
    layout(image, sites).map(|_| ())
}

unsafe fn install(image: &Image, sites: &[usize]) -> Result<(), String> {
    let layout = layout(image, sites)?;
    let _ = LAYOUT.set(layout);
    Ok(())
}

fn layout(image: &Image, sites: &[usize]) -> Result<Layout, String> {
    let member = member_layout(image, sites[0])?;
    let role = role_fields(image, sites[1])?;
    let guild = serialized_fields(image, sites[2]);
    let (&guild_id, &owner) =
        guild.get("id").zip(guild.get("owner_id")).ok_or("the server's properties have no ID or owner")?;
    let properties = Properties::read(&guild)?;
    let multiplier = hash_multiplier(image, sites[3]).ok_or("the ID hash changed")?;
    if !hashes_with(image, sites[0], multiplier) {
        return Err("the member update hashes with another multiplier than the channel server map".into());
    }
    let (channels, channels_bucket) = channel_servers(image, sites[4], sites[3]).ok_or("the channel server map changed")?;
    Ok(Layout { role, guild_id, owner, properties, multiplier, channels, channels_bucket, ..member })
}

/// The member update: among the `GUILD_MEMBER_UPDATE` handler and the
/// functions it calls, the one whose member layout can be read.
fn find_member_update(image: &Image) -> Site {
    let handler = crate::events::locate(image, &["GUILD_MEMBER_UPDATE"]).remove(0)?;
    let mut candidates = vec![handler];
    candidates.extend(code::call_targets(image, handler).unwrap_or_default());
    let mut found: Vec<usize> = candidates
        .into_iter()
        .collect::<HashSet<_>>()
        .into_iter()
        .filter(|&function| member_layout(image, function).is_ok())
        .collect();
    found.sort_unstable();
    match found[..] {
        [one] => Ok(one),
        [] => Err("no member update".into()),
        _ => Err(format!("{} member updates", found.len())),
    }
}

/// The functions loading every one of `words`. A name a serializer writes
/// through a field thunk of its own (see [`field_thunk`]) is loaded where no
/// function's unwind data reaches; it counts for the functions calling the
/// thunk.
fn loading_all(image: &Image, words: &[&[u8]]) -> HashSet<usize> {
    let texts = image.find_data_all(words);
    let all: Vec<usize> = texts.iter().flatten().copied().collect();
    let references = image.lea_references(&all);
    // Each thunk loading a name, by where it loads it.
    let thunks: HashMap<usize, usize> = references
        .iter()
        .filter(|&&(_, site)| image.function(site).is_none())
        .filter_map(|&(_, site)| thunk_at(image, site).map(|start| (start, site)))
        .collect();
    let starts: Vec<usize> = thunks.keys().copied().collect();
    let mut thunk_callers: HashMap<usize, HashSet<usize>> = HashMap::new();
    for (thunk, call) in image.call_references(&starts) {
        if let (Some(&site), Some((caller, _))) = (thunks.get(&thunk), image.function(call)) {
            thunk_callers.entry(site).or_default().insert(caller);
        }
    }
    let mut sets = texts.iter().map(|hits| {
        let hits: HashSet<usize> = hits.iter().copied().collect();
        references
            .iter()
            .filter(|(target, _)| hits.contains(target))
            .flat_map(|&(_, site)| match image.function(site) {
                Some((start, _)) => vec![start],
                None => thunk_callers.get(&site).map(|callers| callers.iter().copied().collect()).unwrap_or_default(),
            })
            .collect::<HashSet<usize>>()
    });
    let first = sets.next().unwrap_or_default();
    sets.fold(first, |all, next| all.intersection(&next).copied().collect())
}

fn unique(found: impl IntoIterator<Item = usize>, what: &str) -> Site {
    let mut found: Vec<usize> = found.into_iter().collect();
    found.sort_unstable();
    found.dedup();
    match found[..] {
        [one] => Ok(one),
        [] => Err(format!("no {what}")),
        _ => Err(format!("{} {what}s", found.len())),
    }
}

/// The serializers of `Role` and of a server's properties.
fn find_serializers(image: &Image) -> (Site, Site) {
    let roles = loading_all(image, &[b"mentionable", b"unicode_emoji", b"permissions", b"position"]);
    // As with the server's, more than one may write a role; they agree on
    // where its fields are.
    let mut found: Vec<(usize, RoleFields)> =
        roles.into_iter().filter_map(|function| Some((function, role_fields(image, function).ok()?))).collect();
    found.sort_unstable_by_key(|&(function, _)| function);
    let places: HashSet<RoleFields> = found.iter().map(|&(_, fields)| fields).collect();
    let role = match (found.first(), places.len()) {
        (Some(&(function, _)), 1) => Ok(function),
        (None, _) => Err("no role serializer".to_owned()),
        _ => Err(format!("role serializers disagree: {places:x?}")),
    };
    // Serializers of a whole server and of its properties may both write
    // them; they agree on where.
    let guilds = loading_all(image, &[b"owner_id", b"discovery_splash", b"home_header"]);
    let mut found: Vec<(usize, (usize, usize))> = guilds
        .into_iter()
        .filter_map(|function| {
            let fields = serialized_fields(image, function);
            // One of 0.1.0.2208's leaves the name out.
            (fields.contains_key("vanity_url_code") && fields.contains_key("name")).then_some(())?;
            Some((function, (*fields.get("id")?, *fields.get("owner_id")?)))
        })
        .collect();
    found.sort_unstable();
    let places: HashSet<(usize, usize)> = found.iter().map(|(_, place)| *place).collect();
    let guild = match (found.first(), places.len()) {
        (Some(&(function, _)), 1) => Ok(function),
        (None, _) => Err("no server serializer".to_owned()),
        _ => Err(format!("server serializers disagree: {places:x?}")),
    };
    (role, guild)
}

/// The ID hash the client state's maps are keyed with, and the merge into
/// its map of channel ID to server: the caller of an ID hash whose map that
/// is. A build may carry the hash more than once, each copy reading its
/// multiplier through a global of its own (2.0.101321 has two); the merge
/// calls the one its map uses.
fn find_hash_and_channel_servers(image: &Image) -> (Site, Site) {
    let callers = |targets: &[usize]| -> HashSet<usize> {
        image
            .call_references(targets)
            .into_iter()
            .filter_map(|(_, site)| image.function(site).map(|(start, _)| start))
            .collect()
    };
    let hashes = image.scan(ID_HASH);
    let mut found: Vec<(usize, usize)> = Vec::new();
    for &hash in &hashes {
        found.extend(
            callers(&[hash])
                .into_iter()
                .filter(|&function| channel_servers(image, function, hash).is_some())
                .map(|function| (hash, function)),
        );
    }
    // From 2.0.101652 the merge calls the map's entry function, which
    // hashes inline with the multiplier's global of one of the hashes.
    if found.is_empty() {
        let globals: Vec<usize> = hashes.iter().filter_map(|&hash| hash_multiplier(image, hash)).collect();
        let loaders = global_loaders(image, &globals);
        for &hash in &hashes {
            let Some(global) = hash_multiplier(image, hash) else { continue };
            let entries: Vec<usize> = loaders
                .get(&global)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&entry| map_entry(image, entry).is_some())
                .collect();
            found.extend(
                callers(&entries)
                    .into_iter()
                    .filter(|&function| channel_servers(image, function, hash).is_some())
                    .map(|function| (hash, function)),
            );
        }
    }
    // 2.0.101989 hashes the channel IDs with a copy given the seed by value
    // (`VALUE_HASH`), whose multiplier's global is another than the ID
    // hash's (which other maps use): the merge calls that copy.
    if found.is_empty() {
        for hash in image.scan(VALUE_HASH) {
            found.extend(
                callers(&[hash])
                    .into_iter()
                    .filter(|&function| channel_servers(image, function, hash).is_some())
                    .map(|function| (hash, function)),
            );
        }
    }
    found.sort_unstable();
    found.dedup();
    match found[..] {
        [(hash, channels)] => (Ok(hash), Ok(channels)),
        [] => (unique(hashes, "ID hash"), Err("no channel server map".into())),
        _ => {
            let error = format!("{} channel server maps", found.len());
            (Err(error.clone()), Err(error))
        }
    }
}

/// Where in the client state the map of channel ID to server is that
/// `function` merges a list into, and the map's bucket size. The list's
/// entries and the map's buckets share one size `B` (`0x28` in 0.1.x, `0x20`
/// in 2.0+), starting with the channel ID and then the `Option<GuildId>`
/// (`cmp qword [entry+8],2` ends the list: its niche). The bucket key is
/// checked at `[ctrl - i*B - B]` (either `[ctrl + neg_i*8 - 0x28]` or
/// `[base - 0x20]` after `shl`/`sub`), and the list cursor steps by `B`.
/// The map's hasher is given to the ID hash as `lea rcx,[state+H]` (its
/// seed to a [`VALUE_HASH`], see [`hasher_argument`]), and its control
/// bytes are read from `[state+H-0x20]` after.
fn channel_servers(image: &Image, function: usize, hash: usize) -> Option<(usize, usize)> {
    let body = code::function(image, function)?;
    if body.len() > 1000 {
        return None;
    }
    let ends = body.iter().any(|instruction| {
        instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op0_kind() == OpKind::Memory
            && instruction.memory_index() == Register::None
            && instruction.memory_displacement64() == 8
            && matches!(instruction.op1_kind(), OpKind::Immediate8to64 | OpKind::Immediate32to64)
            && instruction.immediate(1) == 2
    });
    if !ends {
        return None;
    }
    let mut buckets = HashSet::new();
    for instruction in body.iter() {
        if instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op0_kind() == OpKind::Memory
            && instruction.op1_kind() == OpKind::Register
            && !instruction.is_ip_rel_memory_operand()
            && !matches!(instruction.memory_base(), Register::None | Register::RBP | Register::RSP | Register::RIP)
            && (instruction.memory_index_scale() == 8 || instruction.memory_index() == Register::None)
            && let Some(bucket) = negative(instruction)
            && (0x18..=0x40).contains(&bucket)
            && bucket.is_multiple_of(8)
        {
            buckets.insert(bucket);
        }
    }
    let buckets: Vec<usize> = buckets
        .into_iter()
        .filter(|&bucket| {
            body.iter().any(|instruction| {
                instruction.code() == Code::Add_rm64_imm8
                    && instruction.op0_kind() == OpKind::Register
                    && instruction.immediate(1) == bucket as u64
            })
        })
        .collect();
    let [bucket] = buckets[..] else {
        return merged_through_entry(image, &body, hash);
    };
    let by_value = image.read(hash, VALUE_HASH.span()).is_some_and(|bytes| VALUE_HASH.matches(bytes));
    let mut found = None;
    for (index, instruction) in body.iter().enumerate() {
        if instruction.mnemonic() != Mnemonic::Call || instruction.near_branch_target() as usize != hash {
            continue;
        }
        let Some((base, at)) = hasher_argument(&body, index, by_value) else { continue };
        let table = at.checked_sub(0x20)?;
        let reads = body[index + 1..].iter().take(12).any(|mov| {
            mov.code() == Code::Mov_r64_rm64 && is_mem(mov) && mov.memory_base() == base && mov.memory_displacement64() as usize == table
        });
        if reads && (0x1000..0x40000).contains(&table) {
            if found.is_some_and(|found| found != table) {
                return None;
            }
            found = Some(table);
        }
    }
    found.map(|table| (table, bucket))
}

/// Where the hasher `[base + H]` is that the hash called at `index` is
/// given in `rcx`: as `lea rcx,[base+H]`, or for a hash given the seed by
/// value (2.0.101989) the seed read from it, `mov rcx,[base+H]` or
/// `lea r,[base+H]; mov rcx,[r]`.
fn hasher_argument(body: &[Instruction], index: usize, by_value: bool) -> Option<(Register, usize)> {
    if !by_value {
        let lea = body[index.saturating_sub(4)..index]
            .iter()
            .rev()
            .find(|lea| lea.code() == Code::Lea_r64_m && lea.op0_register() == Register::RCX && is_mem(lea))?;
        return Some((lea.memory_base(), lea.memory_displacement64() as usize));
    }
    let set = code::last_write(body, index, Register::RCX).filter(|&set| set + 4 >= index)?;
    let load = &body[set];
    if load.code() != Code::Mov_r64_rm64 || !is_mem(load) {
        return None;
    }
    if load.memory_displacement64() != 0 {
        return Some((load.memory_base(), load.memory_displacement64() as usize));
    }
    let lea = &body[code::last_write(body, set, load.memory_base())?];
    (lea.code() == Code::Lea_r64_m && is_mem(lea)).then(|| (lea.memory_base(), lea.memory_displacement64() as usize))
}

/// The map entry function at `function` (2.0.101652):
/// `fn(out, &HashMap, key)` with the ID hash inlined. It reads the hasher's
/// seed at `[map + 0x20]` and the multiplier's global (`mov r, [rip + K]`),
/// takes the table from `[map]` and compares a bucket's key with
/// `imul i, i, B; cmp qword [table + i - B], key`, or for a bucket of a
/// power of two `shl i, k; mov t, table; sub t, i; cmp qword [t - B], key`.
/// Returns `(B, K)`.
fn map_entry(image: &Image, function: usize) -> Option<(usize, usize)> {
    let (start, end) = image.function(function)?;
    if start != function || end - start > 0x400 {
        return None;
    }
    let body = code::function(image, function)?;
    let head = &body[..body.len().min(16)];
    let mut maps = vec![Register::RDX];
    maps.extend(head.iter().filter(|copy| {
        matches!(copy.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
            && copy.op0_kind() == OpKind::Register
            && copy.op1_kind() == OpKind::Register
            && copy.op1_register() == Register::RDX
    }).map(Instruction::op0_register));
    let seeded = head.iter().any(|load| {
        load.code() == Code::Mov_r64_rm64 && is_mem(load) && maps.contains(&load.memory_base()) && load.memory_displacement64() == 0x20
    });
    let global = body.iter().take(32).find_map(|load| {
        (load.code() == Code::Mov_r64_rm64 && load.is_ip_rel_memory_operand()).then(|| load.ip_rel_memory_address() as usize)
    })?;
    let bucket = body.iter().enumerate().find_map(|(index, scale)| {
        let (bucket, scaled) = match scale.code() {
            Code::Imul_r64_rm64_imm32 | Code::Imul_r64_rm64_imm8 => (scale.immediate(2) as usize, scale.op0_register()),
            Code::Shl_rm64_imm8 if scale.op0_kind() == OpKind::Register && scale.immediate8() < 12 => {
                (1usize << scale.immediate8(), scale.op0_register())
            }
            _ => return None,
        };
        let at = index + 1 + body[index + 1..(index + 5).min(body.len())].iter().position(|next| {
            next.mnemonic() == Mnemonic::Cmp
                && next.op0_kind() == OpKind::Memory
                && next.memory_displacement64() as i64 == -(bucket as i64)
        })?;
        let compare = &body[at];
        // The register holding the table: the compare's base, or with no
        // index, what the base was copied from before `sub base, i`.
        let mut table = compare.memory_base();
        if compare.memory_index() != scaled {
            let subtracted = code::last_write(&body, at, table)?;
            let sub = &body[subtracted];
            if compare.memory_index() != Register::None
                || !matches!(sub.code(), Code::Sub_r64_rm64 | Code::Sub_rm64_r64)
                || sub.op0_kind() != OpKind::Register
                || sub.op1_kind() != OpKind::Register
                || sub.op1_register() != scaled
            {
                return None;
            }
            let copy = &body[code::last_write(&body, subtracted, table)?];
            if !matches!(copy.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64) || copy.op1_kind() != OpKind::Register {
                return None;
            }
            table = copy.op1_register();
        }
        let loaded = &body[code::last_write(&body, at, table)?];
        (loaded.code() == Code::Mov_r64_rm64
            && is_mem(loaded)
            && maps.contains(&loaded.memory_base())
            && loaded.memory_displacement64() == 0)
            .then_some(bucket)
    })?;
    (seeded && (0x10..=0x1000).contains(&bucket)).then_some((bucket, global))
}

/// The offset `T` of the map given to the call at `index` in `rdx`, as
/// `lea rdx, [state + T]`, or `add r, T` (or `lea r, [state + T]`) then
/// `mov rdx, r`.
fn map_argument(body: &[Instruction], index: usize) -> Option<usize> {
    let mut at = code::last_write(body, index, Register::RDX)?;
    let copy = &body[at];
    if matches!(copy.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
        && copy.op0_kind() == OpKind::Register
        && copy.op1_kind() == OpKind::Register
    {
        at = code::last_write(body, at, copy.op1_register())?;
    }
    let set = &body[at];
    match set.code() {
        Code::Lea_r64_m if is_mem(set) && !matches!(set.memory_base(), Register::RSP | Register::RBP) => {
            Some(set.memory_displacement64() as usize)
        }
        Code::Add_rm64_imm32 if set.op0_kind() == OpKind::Register => Some(set.immediate(1) as usize),
        _ => None,
    }
}

/// The channel server map a merge of 2.0.101652 (`body`) gives the map
/// entry function, and its bucket size: the entry hashes with the same
/// multiplier as `hash`, its buckets are the size the merge steps through
/// its list by, and the map is `state + T` in `0x1000..0x40000`.
fn merged_through_entry(image: &Image, body: &[Instruction], hash: usize) -> Option<(usize, usize)> {
    let multiplier = hash_multiplier(image, hash)?;
    let mut found = None;
    for (index, call) in body.iter().enumerate() {
        if call.mnemonic() != Mnemonic::Call || call.op0_kind() != OpKind::NearBranch64 {
            continue;
        }
        let Some((bucket, global)) = map_entry(image, call.near_branch64() as usize) else { continue };
        let steps = body.iter().any(|step| {
            step.code() == Code::Add_rm64_imm8 && step.op0_kind() == OpKind::Register && step.immediate(1) == bucket as u64
        });
        let Some(table) = map_argument(body, index) else { continue };
        if global != multiplier || !steps || !(0x18..=0x40).contains(&bucket) || !(0x1000..0x40000).contains(&table) {
            continue;
        }
        if found.is_some_and(|found| found != (table, bucket)) {
            return None;
        }
        found = Some((table, bucket));
    }
    found
}

/// The functions loading each of the globals at `targets` with
/// `mov r64, [rip + K]`, by global.
fn global_loaders(image: &Image, targets: &[usize]) -> HashMap<usize, HashSet<usize>> {
    let mut found: HashMap<usize, HashSet<usize>> = HashMap::new();
    for section in image.sections().iter().filter(|section| section.executable) {
        let Some(bytes) = image.read(section.address, section.len) else { continue };
        for opcode in memchr::memchr_iter(0x8b, bytes) {
            // REX.W (48) or REX.WR (4C), MOV r64, r/m64, ModRM mod=00 rm=101.
            let Some(at) = opcode.checked_sub(1) else { continue };
            let Some(instruction) = bytes.get(at..at + 7) else { continue };
            if !matches!(instruction[0], 0x48 | 0x4c) || instruction[2] & 0xc7 != 0x05 {
                continue;
            }
            let delta = i32::from_le_bytes([instruction[3], instruction[4], instruction[5], instruction[6]]) as isize;
            let site = section.address + at;
            if let Some(target) = (site + 7).checked_add_signed(delta)
                && targets.contains(&target)
                && let Some((start, _)) = image.function(site)
            {
                found.entry(target).or_default().insert(start);
            }
        }
    }
    found
}

/// The global `mov rcx,[rip+K]` of the hash at `function` reads, an
/// [`ID_HASH`] or a [`VALUE_HASH`]. The hash is a leaf with no unwind data,
/// so its bytes are matched as found.
fn hash_multiplier(image: &Image, function: usize) -> Option<usize> {
    let bytes = image.read(function, ID_HASH.span())?;
    (ID_HASH.matches(bytes) || VALUE_HASH.matches(bytes)).then(|| image.rel32(function + 9)).flatten()
}

/// Whether the member update at `function` hashes with the multiplier
/// whose global is `global`, as the lookups here do for its servers and
/// members too: it, or a function it calls, reads the global or is a hash
/// reading it. Copies of the hash with another global hash other maps
/// (2.0.101989's [`ID_HASH`]).
fn hashes_with(image: &Image, function: usize, global: usize) -> bool {
    let mut functions = vec![function];
    functions.extend(code::call_targets(image, function).unwrap_or_default());
    functions.sort_unstable();
    functions.dedup();
    functions.into_iter().any(|function| {
        hash_multiplier(image, function) == Some(global)
            || code::function(image, function).is_some_and(|body| {
                body.iter().any(|load| {
                    load.code() == Code::Mov_r64_rm64 && load.is_ip_rel_memory_operand() && load.ip_rel_memory_address() as usize == global
                })
            })
    })
}

/// The length a name is given with after its `lea`: `mov r8d, len`
/// (`mov r9d, len` for a name in `r8`), or `push len; pop`.
fn name_length(after: &[Instruction], register: Register) -> Option<usize> {
    after.iter().take(4).find_map(|next| match next.mnemonic() {
        Mnemonic::Push if next.op0_kind() != OpKind::Register => Some(next.immediate(0) as usize),
        Mnemonic::Mov if next.op0_register() == register && next.op1_kind() == OpKind::Immediate32 => {
            Some(next.immediate32() as usize)
        }
        _ => None,
    })
}

/// The name a field thunk at `start` writes its field with. 2.0.101321's
/// serializers write some fields through a small frameless function of the
/// field's own, given the field's address in `rdx`:
/// `cmp byte [rcx], 0; jne ..; mov r9, rdx; lea rdx, [name];
/// mov r8d, len; jmp ..`.
fn field_thunk(image: &Image, start: usize) -> Option<String> {
    let code = image.read(start, 0x30)?;
    let body: Vec<Instruction> = code::instructions(code, start).take(8).collect();
    let end = body.iter().position(|instruction| instruction.mnemonic() == Mnemonic::Jmp && instruction.op0_kind() == OpKind::NearBranch64)?;
    let body = &body[..end];
    if body.iter().any(|instruction| matches!(instruction.mnemonic(), Mnemonic::Call | Mnemonic::Ret | Mnemonic::Int3)) {
        return None;
    }
    let keeps_field = |instruction: &Instruction| {
        matches!(instruction.code(), Code::Mov_r64_rm64 | Code::Mov_rm64_r64)
            && instruction.op0_kind() == OpKind::Register
            && instruction.op0_register() == Register::R9
            && instruction.op1_kind() == OpKind::Register
            && instruction.op1_register() == Register::RDX
    };
    // It starts with the serializer's error check or with keeping the field.
    let first = body.first()?;
    let checks = first.code() == Code::Cmp_rm8_imm8 && first.op0_kind() == OpKind::Memory && first.memory_base() == Register::RCX;
    if !checks && !keeps_field(first) {
        return None;
    }
    let moved = body.iter().position(keeps_field)?;
    let (at, name) = body.iter().enumerate().skip(moved + 1).find(|(_, instruction)| {
        instruction.code() == Code::Lea_r64_m && instruction.op0_register() == Register::RDX && instruction.is_ip_rel_memory_operand()
    })?;
    let length = name_length(&body[at + 1..], Register::R8D).filter(|&length| length <= 64)?;
    let text = image.read(name.ip_rel_memory_address() as usize, length)?;
    std::str::from_utf8(text).ok().map(str::to_owned)
}

/// The start of the field thunk that loads a name at `site`, if `site` is
/// in one.
fn thunk_at(image: &Image, site: usize) -> Option<usize> {
    (site.saturating_sub(0x10)..site).find(|&start| {
        field_thunk(image, start).is_some()
            && code::instructions(image.read(start, site + 7 - start).unwrap_or_default(), start)
                .any(|instruction| instruction.ip() as usize == site)
    })
}

/// The fields a serde serializer writes, by name: each `lea rdx, [name]`
/// with its length in `r8`, after a `lea r9, [reg + offset]` of the field;
/// each call of a field thunk (see [`field_thunk`]) after a
/// `lea rdx, [reg + offset]`; and each `lea r8, [name]` with its length in
/// `r9` followed by a `lea` of the field from the register the other fields
/// are read from.
fn serialized_fields(image: &Image, function: usize) -> HashMap<String, usize> {
    let mut fields = HashMap::new();
    let Some(body) = code::function(image, function) else { return fields };
    let field_address = |instruction: &Instruction, register: Register| {
        instruction.code() == Code::Lea_r64_m
            && instruction.op0_register() == register
            && !instruction.is_ip_rel_memory_operand()
            && instruction.memory_index() == Register::None
            && !matches!(instruction.memory_base(), Register::RSP | Register::RBP)
    };
    // The register the fields are read from: the most common base of the
    // fields given in `r9`.
    let mut bases: HashMap<Register, usize> = HashMap::new();
    for instruction in body.iter() {
        if field_address(instruction, Register::R9) {
            *bases.entry(instruction.memory_base()).or_default() += 1;
        }
    }
    let base = bases.into_iter().max_by_key(|&(_, count)| count).map(|(base, _)| base);
    let mut extra: Vec<(String, usize)> = Vec::new();
    for (index, instruction) in body.iter().enumerate() {
        if instruction.mnemonic() == Mnemonic::Call
            && instruction.op0_kind() == OpKind::NearBranch64
            && let Some(name) = field_thunk(image, instruction.near_branch64() as usize)
        {
            let given = body[index.saturating_sub(4)..index].iter().rev().find_map(|earlier| {
                if field_address(earlier, Register::RDX) {
                    Some(earlier.memory_displacement64() as usize)
                } else if earlier.code() == Code::Mov_r64_rm64
                    && earlier.op0_register() == Register::RDX
                    && earlier.op1_kind() == OpKind::Register
                    && Some(earlier.op1_register()) == base
                {
                    Some(0)
                } else {
                    None
                }
            });
            if let Some(at) = given {
                extra.push((name, at));
            }
        }
        if instruction.code() == Code::Lea_r64_m
            && instruction.op0_register() == Register::R8
            && instruction.is_ip_rel_memory_operand()
            && let Some(base) = base
            && let Some(length) = name_length(&body[index + 1..], Register::R9D).filter(|&length| length <= 64)
            && let Some(value) = body[index + 1..].iter().take(10).find(|later| {
                later.code() == Code::Lea_r64_m
                    && !later.is_ip_rel_memory_operand()
                    && later.memory_index() == Register::None
                    && later.memory_base() == base
            })
            && let Some(text) = image.read(instruction.ip_rel_memory_address() as usize, length)
            && let Ok(name) = std::str::from_utf8(text)
        {
            extra.push((name.to_owned(), value.memory_displacement64() as usize));
        }
    }
    let mut offset = None;
    for (index, instruction) in body.iter().enumerate() {
        if instruction.code() == Code::Lea_r64_m
            && instruction.op0_register() == Register::R9
            && !instruction.is_ip_rel_memory_operand()
            && instruction.memory_index() == Register::None
        {
            offset = Some(instruction.memory_displacement64() as usize);
        } else if instruction.code() == Code::Mov_r64_rm64
            && instruction.op0_register() == Register::R9
            && instruction.op1_kind() == OpKind::Register
        {
            offset = Some(0);
        } else if instruction.code() == Code::Lea_r64_m
            && instruction.op0_register() == Register::RDX
            && instruction.is_ip_rel_memory_operand()
        {
            let length = name_length(&body[index + 1..], Register::R8D);
            if let (Some(length), Some(at)) = (length.filter(|&length| length <= 64), offset.take())
                && let Some(text) = image.read(instruction.ip_rel_memory_address() as usize, length)
                && let Ok(name) = std::str::from_utf8(text)
            {
                fields.entry(name.to_owned()).or_insert(at);
            }
        }
    }
    for (name, at) in extra {
        fields.entry(name).or_insert(at);
    }
    fields
}

fn role_fields(image: &Image, function: usize) -> Result<RoleFields, String> {
    let fields = serialized_fields(image, function);
    let get = |name: &str| fields.get(name).copied().ok_or_else(|| format!("the role serializer writes no {name}"));
    Ok(RoleFields {
        id: get("id")?,
        name: get("name")?,
        color: get("color")?,
        position: get("position")?,
        permissions: get("permissions")?,
        hoist: get("hoist")?,
        managed: get("managed")?,
        mentionable: get("mentionable")?,
    })
}

fn is_mem(instruction: &Instruction) -> bool {
    instruction.op_count() == 2
        && instruction.op1_kind() == OpKind::Memory
        && instruction.memory_index() == Register::None
        && !instruction.is_ip_rel_memory_operand()
}

fn negative(instruction: &Instruction) -> Option<usize> {
    let displacement = instruction.memory_displacement64() as i64;
    (displacement < 0).then(|| displacement.unsigned_abs() as usize)
}

/// The size an `imul r, r, size` or `lea r, [x + x*4]; shl r, 5` makes
/// an index into, in `body`.
fn index_sizes(body: &[Instruction]) -> Vec<usize> {
    let mut sizes = Vec::new();
    for (index, instruction) in body.iter().enumerate() {
        if matches!(instruction.code(), Code::Imul_r64_rm64_imm32 | Code::Imul_r64_rm64_imm8) {
            sizes.push(instruction.immediate(2) as usize);
        }
        if instruction.code() == Code::Lea_r64_m
            && instruction.memory_base() != Register::None
            && instruction.memory_base() == instruction.memory_index()
            && instruction.memory_displacement64() == 0
            && let Some(next) = body.get(index + 1)
            && next.code() == Code::Shl_rm64_imm8
            && next.op0_register() == instruction.op0_register()
        {
            sizes.push((instruction.memory_index_scale() as usize + 1) << next.immediate8());
        }
    }
    sizes
}

/// The member lookup at `function`: `fn(&IndexMap, &UserId)`, comparing
/// `[entries + i * size + key]` with the ID. Returns `(size, key)`.
fn member_lookup(image: &Image, function: usize) -> Option<(usize, usize)> {
    let (start, end) = image.function(function)?;
    if start != function || end - start > 0x200 {
        return None;
    }
    let body = code::function(image, function)?;
    // The map's length is read first: one entry needs no hashing.
    if !body.iter().take(12).any(|instruction| {
        instruction.code() == Code::Mov_r64_rm64 && instruction.memory_base() == Register::RCX && instruction.memory_displacement64() == 0x10
    }) {
        return None;
    }
    let size = *index_sizes(&body).first()?;
    // The entries' pointer, `[map+8]`, is kept in a register (`r8` up to
    // 2.0.100863, `rdi` in 2.0.101321) that the key comparisons read from.
    let entries: HashSet<Register> = body
        .iter()
        .filter(|instruction| {
            instruction.code() == Code::Mov_r64_rm64 && is_mem(instruction) && instruction.memory_displacement64() == 8
        })
        .map(Instruction::op0_register)
        .collect();
    let key = body.iter().find_map(|instruction| {
        (instruction.mnemonic() == Mnemonic::Cmp
            && instruction.op1_kind() == OpKind::Memory
            && entries.contains(&instruction.memory_base())
            && instruction.memory_displacement64() < size as u64)
            .then(|| instruction.memory_displacement64() as usize)
    })?;
    ((0x40..=0x400).contains(&size) && key + 8 <= size).then_some((size, key))
}

/// The member lookup inlined into the member update (2.0.102128), for a
/// server whose bucket ends at `guild`: what [`member_lookup`] reads from a
/// function of its own. The entries are loaded (`mov e, [guild - M + 8]`) and
/// the one entry of a map of one is compared with the ID (`cmp id, [e + key]`).
/// In a larger map the entry is found through the table: `imul i, i, size;
/// cmp id, [e + i + key]`. The map's length, table, mask and hash seed are
/// read from the same `guild - M`, where [`read_member`] reads them. Returns
/// `(M, size, key)`, which every copy of the lookup must agree on.
fn inlined_member_lookup(body: &[Instruction], guild: Register) -> Option<(usize, usize, usize)> {
    // How far back from the bucket's end `mov r, [guild - back]` reads.
    let back = |load: &Instruction| {
        (load.code() == Code::Mov_r64_rm64 && is_mem(load) && load.memory_base() == guild).then(|| negative(load)).flatten()
    };
    let compared_id = |compare: &Instruction| match compare.code() {
        Code::Cmp_r64_rm64 if compare.op1_kind() == OpKind::Memory => Some(compare.op0_register()),
        Code::Cmp_rm64_r64 if compare.op0_kind() == OpKind::Memory => Some(compare.op1_register()),
        _ => None,
    };
    let mut found = None;
    for (index, hashed) in body.iter().enumerate() {
        let Some(id) = compared_id(hashed) else { continue };
        let (base, scaled) = (hashed.memory_base(), hashed.memory_index());
        if scaled == Register::None || base == Register::None || hashed.memory_index_scale() != 1 {
            continue;
        }
        let key = hashed.memory_displacement64() as usize;
        for (entries, entry) in [(base, scaled), (scaled, base)] {
            let Some(size) = code::last_write(body, index, entry)
                .filter(|&at| at + 8 > index)
                .map(|at| &body[at])
                .filter(|scale| matches!(scale.code(), Code::Imul_r64_rm64_imm32 | Code::Imul_r64_rm64_imm8))
                .map(|scale| scale.immediate(2) as usize)
                .filter(|size| (0x40..=0x400).contains(size) && key.checked_add(8).is_some_and(|end| end <= *size))
            else {
                continue;
            };
            for (at, load) in body.iter().enumerate().filter(|(_, load)| load.op0_register() == entries) {
                let Some(members) = back(load).map(|back| back + 8) else { continue };
                let one = body[at + 1..].iter().take(8).any(|compare| {
                    compared_id(compare) == Some(id)
                        && compare.memory_base() == entries
                        && compare.memory_index() == Register::None
                        && compare.memory_displacement64() as usize == key
                });
                let map = [0x10, 0x18, 0x20, 0x38]
                    .into_iter()
                    .all(|field| members > field && body.iter().any(|load| back(load) == Some(members - field)));
                if !one || !map {
                    continue;
                }
                if found.is_some_and(|found| found != (members, size, key)) {
                    return None;
                }
                found = Some((members, size, key));
            }
        }
    }
    found
}

/// The role ranking at `function` walks a role map whose buckets are this
/// big: `fn(out, guild, role_ids, len, &roles)`.
fn role_ranking(image: &Image, function: usize) -> Option<usize> {
    let body = code::function(image, function)?;
    // The fifth argument, the role map, is read from the stack first.
    let reads_map = body.iter().take(16).any(|instruction| {
        instruction.code() == Code::Mov_r64_rm64 && instruction.memory_base() == Register::RSP && instruction.memory_displacement64() >= 0x28
    });
    let size = *index_sizes(&body).first()?;
    (reads_map && (0x40..=0x200).contains(&size)).then_some(size)
}

/// Reads the member layout from the member update at `function`, or says
/// why it is not one.
pub(crate) fn member_layout(image: &Image, function: usize) -> Result<Layout, String> {
    let body = code::function(image, function).ok_or("unreadable")?;
    // `mov rax,[guild-R]; add rax,0x10; mov r8,[member+X]; mov r9,[member+X+8]`
    // and the call of the role ranking.
    let mut ranking = None;
    for (index, instruction) in body.iter().enumerate() {
        if instruction.code() != Code::Mov_r64_rm64 || !is_mem(instruction) {
            continue;
        }
        let Some(roles) = negative(instruction) else { continue };
        let Some(add) = body.get(index + 1) else { continue };
        if add.code() != Code::Add_rm64_imm8 || add.op0_register() != instruction.op0_register() || add.immediate8() != 0x10 {
            continue;
        }
        let window = &body[index + 2..(index + 8).min(body.len())];
        let load = |register: Register| {
            window.iter().find(|next| next.code() == Code::Mov_r64_rm64 && next.op0_register() == register && is_mem(next)).copied()
        };
        let (Some(pointer), Some(length)) = (load(Register::R8), load(Register::R9)) else { continue };
        if pointer.memory_base() != length.memory_base() || length.memory_displacement64() != pointer.memory_displacement64() + 8 {
            continue;
        }
        let call = body[index..(index + 14).min(body.len())]
            .iter()
            .find(|next| next.mnemonic() == Mnemonic::Call && next.op0_kind() == OpKind::NearBranch64);
        let Some(bucket) = call.and_then(|call| role_ranking(image, call.near_branch64() as usize)) else { continue };
        ranking = Some((instruction.memory_base(), roles, pointer.memory_displacement64() as usize, bucket));
        break;
    }
    let (guild, roles, member_roles, role_bucket) = ranking.ok_or("no role ranking of a member")?;
    // `lea rcx,[guild-M]` given to the member lookup, or the lookup itself.
    let mut lookup = None;
    for (index, instruction) in body.iter().enumerate() {
        if instruction.code() != Code::Lea_r64_m || instruction.op0_register() != Register::RCX || !is_mem(instruction) {
            continue;
        }
        let Some(members) = negative(instruction).filter(|&members| members != roles) else { continue };
        let call = body[index + 1..(index + 6).min(body.len())]
            .iter()
            .find(|next| next.mnemonic() == Mnemonic::Call && next.op0_kind() == OpKind::NearBranch64);
        if let Some((entry, key)) = call.and_then(|call| member_lookup(image, call.near_branch64() as usize)) {
            lookup = Some((members, entry, key));
            break;
        }
    }
    let (members, member_entry, member_key) =
        lookup.or_else(|| inlined_member_lookup(&body, guild)).ok_or("no member lookup")?;
    // `imul i,i,B; cmp qword [table + i - B], id`, the table loaded from
    // `[state + T]`.
    let mut guilds = None;
    for (index, instruction) in body.iter().enumerate() {
        if !matches!(instruction.code(), Code::Imul_r64_rm64_imm32 | Code::Imul_r64_rm64_imm8) {
            continue;
        }
        let bucket = instruction.immediate(2) as usize;
        let Some(compare) = body[index + 1..(index + 3).min(body.len())].iter().find(|next| {
            next.mnemonic() == Mnemonic::Cmp
                && next.op0_kind() == OpKind::Memory
                && next.memory_index() == instruction.op0_register()
                && next.memory_displacement64() as i64 == -(bucket as i64)
        }) else {
            continue;
        };
        let table = compare.memory_base();
        let loaded = body[..index].iter().rev().take(40).find(|earlier| {
            earlier.code() == Code::Mov_r64_rm64 && earlier.op0_register() == table && is_mem(earlier)
        });
        if let Some(loaded) = loaded.filter(|loaded| loaded.memory_displacement64() >= 0x1000) {
            guilds = Some((loaded.memory_displacement64() as usize, bucket));
            break;
        }
    }
    // From 2.0.101652 the lookup is a map entry function given `lea rdx,
    // [state + T]`: the map, whose table is its first field.
    if guilds.is_none() {
        guilds = body.iter().enumerate().find_map(|(index, call)| {
            if call.mnemonic() != Mnemonic::Call || call.op0_kind() != OpKind::NearBranch64 {
                return None;
            }
            let (bucket, _) = map_entry(image, call.near_branch64() as usize)?;
            let table = map_argument(&body, index)?;
            (table >= 0x1000).then_some((table, bucket))
        });
    }
    let (guilds, guild_bucket) = guilds.ok_or("no server lookup")?;
    if members >= guild_bucket || roles >= guild_bucket {
        return Err("the members or roles lie outside the server".into());
    }
    let role = RoleFields { id: 0, name: 0, color: 0, position: 0, permissions: 0, hoist: 0, managed: 0, mentionable: 0 };
    Ok(Layout {
        guilds,
        guild_bucket,
        members,
        roles,
        member_entry,
        member_key,
        member_roles,
        role_bucket,
        role,
        guild_id: 0,
        owner: 0,
        properties: NO_PROPERTIES,
        multiplier: 0,
        channels: 0,
        channels_bucket: 0,
    })
}

// ---------------------------------------------------------------------------
// Reading

/// A server role, as decorators are told it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Role {
    pub(crate) id: u64,
    pub(crate) name: String,
    /// `0xRRGGBB`, 0 for none.
    pub(crate) color: u32,
    pub(crate) position: i32,
    pub(crate) permissions: u64,
    pub(crate) hoist: bool,
    pub(crate) managed: bool,
    pub(crate) mentionable: bool,
}

/// What the client state says of a message's author in its server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Member {
    /// The author's roles, highest first, `@everyone` left out.
    pub(crate) roles: Vec<Role>,
    /// `@everyone`'s permissions and the roles', together.
    pub(crate) permissions: u64,
}

/// What is known of a message's author in its server.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Author {
    pub(crate) owner: bool,
    /// `None` while Phoenix has not loaded the member.
    pub(crate) member: Option<Member>,
}

fn word(bytes: &[u8], offset: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(offset..offset + 8)?.try_into().ok()?))
}

fn dword(bytes: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(offset..offset + 4)?.try_into().ok()?))
}

/// The hash the maps give `key`, with the map's `seed` and the multiplier.
fn hash(key: u64, seed: u64, multiplier: u64) -> u64 {
    let product = u128::from(key ^ seed) * u128::from(multiplier);
    (product as u64) ^ ((product >> 64) as u64)
}

/// Probes a hash table (`ctrl`, `mask`) for the bucket whose `matches`
/// holds, as hashbrown does: groups of 16 control bytes, the hash's top 7
/// bits in a full byte, an empty byte (`0xff`) ending the search.
fn probe(ctrl: usize, mask: usize, hash: u64, mut matches: impl FnMut(usize) -> bool) -> Option<usize> {
    if ctrl < 0x10000 || mask >= 1 << 24 || (mask + 1) & mask != 0 {
        return None;
    }
    let top = (hash >> 57) as u8;
    let mut position = hash as usize & mask;
    let mut stride = 0;
    for _ in 0..64 {
        let group = memory::read(ctrl + position, 16)?;
        for (offset, &byte) in group.iter().enumerate() {
            if byte == top {
                let index = (position + offset) & mask;
                if matches(index) {
                    return Some(index);
                }
            }
        }
        if group.contains(&0xff) {
            return None;
        }
        stride += 16;
        position = (position + stride) & mask;
    }
    None
}

/// One line of text from an `Arc<str>` (pointer to the `ArcInner`, length).
fn arc_text(pointer: u64, length: u64) -> Option<String> {
    if pointer < 0x10000 || length > 200 {
        return None;
    }
    String::from_utf8(memory::read(pointer as usize + 16, length as usize)?).ok()
}

/// The server of `channel`, from the first of the signed-in accounts'
/// client states that has the channel: a channel is in the same server
/// whichever account looks.
pub(crate) fn server_of(channel: u64) -> Option<u64> {
    crate::events::from_stores(|store| channel_server(store, channel))
}

/// The server channel `channel` is in, from the client state's map of
/// channel to server: buckets of `0x28` bytes, the channel ID, then an
/// `Option<GuildId>` (tag, value). Messages Phoenix loads from history
/// carry no server, so it is found from the channel.
fn channel_server(store: usize, channel: u64) -> Option<u64> {
    let layout = LAYOUT.get()?;
    let multiplier = memory::read_usize(memory::read_usize(layout.multiplier)?)? as u64;
    let table = memory::read(store + layout.channels, 0x28)?;
    let (ctrl, mask, seed) = (word(&table, 0)? as usize, word(&table, 8)? as usize, word(&table, 0x20)?);
    let bucket_of = |index: usize| ctrl.wrapping_sub((index + 1) * layout.channels_bucket);
    let index = probe(ctrl, mask, hash(channel, seed, multiplier), |index| {
        memory::read_usize(bucket_of(index)) == Some(channel as usize)
    })?;
    let value = memory::read(bucket_of(index) + 8, 16)?;
    (word(&value, 0)? == 1).then(|| word(&value, 8)).flatten().filter(|&guild| guild != 0)
}

/// Whether the client state `store` has `channel` in the same map; `None`
/// when the map cannot be read. With several accounts signed in, it tells
/// whose state a channel is in.
pub(crate) fn has_channel(store: usize, channel: u64) -> Option<bool> {
    let layout = LAYOUT.get()?;
    let multiplier = memory::read_usize(memory::read_usize(layout.multiplier)?)? as u64;
    let table = memory::read(store + layout.channels, 0x28)?;
    let (ctrl, mask, seed) = (word(&table, 0)? as usize, word(&table, 8)? as usize, word(&table, 0x20)?);
    if ctrl < 0x10000 {
        return None;
    }
    let bucket_of = |index: usize| ctrl.wrapping_sub((index + 1) * layout.channels_bucket);
    let found = probe(ctrl, mask, hash(channel, seed, multiplier), |index| {
        memory::read_usize(bucket_of(index)) == Some(channel as usize)
    });
    Some(found.is_some())
}

/// Read again at most this often: a line asks every frame.
const FRESH: Duration = Duration::from_millis(500);

type Authors = HashMap<(u64, u64), (Instant, Option<Author>)>;
static AUTHORS: Mutex<Option<Authors>> = Mutex::new(None);

/// What the signed-in accounts' client states say of user `user` in server
/// `guild`, from the first that has the server. `None` when none has it or
/// the layout is not known.
pub(crate) fn author(guild: u64, user: u64) -> Option<Author> {
    let layout = LAYOUT.get()?;
    let now = Instant::now();
    let mut authors = AUTHORS.lock().unwrap_or_else(PoisonError::into_inner);
    let authors = authors.get_or_insert_with(HashMap::new);
    if let Some((read, author)) = authors.get(&(guild, user))
        && now.duration_since(*read) < FRESH
    {
        return author.clone();
    }
    let author = crate::events::from_stores(|store| read_author(layout, store, guild, user));
    if authors.len() >= 1024 {
        authors.retain(|_, (read, _)| now.duration_since(*read) < FRESH);
    }
    authors.insert((guild, user), (now, author.clone()));
    author
}

/// The role `role` of server `guild`, as the client state at `store` has
/// it: for a role's menu, which knows only its ID.
pub(crate) fn role(store: usize, guild: u64, role: u64) -> Option<Role> {
    let layout = LAYOUT.get()?;
    let multiplier = memory::read_usize(memory::read_usize(layout.multiplier)?)? as u64;
    let (_, end) = guild_bucket(layout, store, guild, multiplier)?;
    read_roles(layout, end)?.into_iter().find(|found| found.id == role)
}

/// The server role `role` and its server, from whichever server in the
/// signed-in accounts' client states has it: for a role's menu in a
/// profile, which knows only the role's ID.
pub(crate) fn role_anywhere(role: u64) -> Option<(u64, Role)> {
    // Phoenix builds an open menu again as it draws, so the last answer is
    // kept for a moment.
    static LAST: Mutex<Option<(u64, Instant, Option<(u64, Role)>)>> = Mutex::new(None);
    let now = Instant::now();
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((id, read, found)) = last.as_ref()
        && *id == role
        && now.duration_since(*read) < FRESH
    {
        return found.clone();
    }
    let found = crate::events::from_stores(|store| find_role(store, role));
    *last = Some((role, now, found.clone()));
    found
}

fn find_role(store: usize, role: u64) -> Option<(u64, Role)> {
    let layout = LAYOUT.get()?;
    let table = memory::read(store + layout.guilds, 0x20)?;
    let (ctrl, mask) = (word(&table, 0)? as usize, word(&table, 8)? as usize);
    if ctrl < 0x10000 || mask >= 1 << 16 || (mask + 1) & mask != 0 {
        return None;
    }
    let control = memory::read(ctrl, mask + 1)?;
    control.iter().enumerate().filter(|(_, byte)| *byte & 0x80 == 0).find_map(|(index, _)| {
        let bucket = ctrl.wrapping_sub((index + 1) * layout.guild_bucket);
        let guild = memory::read_usize(bucket)? as u64;
        // A server's properties name it: a check that this is a server.
        if memory::read_usize(bucket + 8 + layout.guild_id)? as u64 != guild {
            return None;
        }
        let found = read_roles(layout, bucket + layout.guild_bucket)?.into_iter().find(|found| found.id == role)?;
        Some((guild, found))
    })
}

/// The most members of one server read from the client state.
const MOST_LOADED: usize = 20_000;

/// The members of server `guild` that the client state at `store` has
/// loaded, each as its user ID and role IDs, in the order Phoenix added
/// them (the first `MOST_LOADED`).
pub(crate) fn loaded_members(store: usize, guild: u64) -> Option<Vec<(u64, Vec<u64>)>> {
    let layout = LAYOUT.get()?;
    let multiplier = memory::read_usize(memory::read_usize(layout.multiplier)?)? as u64;
    let (_, end) = guild_bucket(layout, store, guild, multiplier)?;
    // The members' index map: entries pointer +8, length +0x10.
    let map = memory::read(end - layout.members, 0x18)?;
    let (entries, len) = (word(&map, 8)? as usize, word(&map, 0x10)? as usize);
    if len > 10_000_000 {
        return None;
    }
    let len = len.min(MOST_LOADED);
    if len == 0 {
        return Some(Vec::new());
    }
    let bytes = memory::read(entries, len * layout.member_entry)?;
    bytes
        .chunks_exact(layout.member_entry)
        .map(|entry| {
            let user = word(entry, layout.member_key)?;
            let (pointer, count) = (word(entry, layout.member_roles)? as usize, word(entry, layout.member_roles + 8)? as usize);
            if count > 250 {
                return None;
            }
            let roles = if count == 0 {
                Vec::new()
            } else {
                memory::read(pointer, count * 8)?.as_chunks::<8>().0.iter().map(|chunk| u64::from_le_bytes(*chunk)).collect()
            };
            Some((user, roles))
        })
        .collect()
}

/// Whether `id` is a server's, as the client state at `store` has its
/// servers.
pub(crate) fn is_server(store: usize, id: u64) -> bool {
    LAYOUT.get().is_some_and(|layout| {
        memory::read_usize(layout.multiplier)
            .and_then(memory::read_usize)
            .is_some_and(|multiplier| guild_bucket(layout, store, id, multiplier as u64).is_some())
    })
}

/// Where server `guild`'s value starts in the client state's map of
/// servers, and where its bucket ends.
fn guild_bucket(layout: &Layout, store: usize, guild: u64, multiplier: u64) -> Option<(usize, usize)> {
    let table = memory::read(store + layout.guilds, 0x28)?;
    let (ctrl, mask, seed) = (word(&table, 0)? as usize, word(&table, 8)? as usize, word(&table, 0x20)?);
    let bucket_of = |index: usize| ctrl.wrapping_sub((index + 1) * layout.guild_bucket);
    let index = probe(ctrl, mask, hash(guild, seed, multiplier), |index| {
        memory::read_usize(bucket_of(index)) == Some(guild as usize)
    })?;
    let bucket = bucket_of(index);
    let value = bucket + 8;
    // A server's properties name it: a check that this is a server.
    if memory::read_usize(value + layout.guild_id)? as u64 != guild {
        return None;
    }
    Some((value, bucket + layout.guild_bucket))
}

fn read_author(layout: &Layout, store: usize, guild: u64, user: u64) -> Option<Author> {
    let multiplier = memory::read_usize(memory::read_usize(layout.multiplier)?)? as u64;
    let (value, end) = guild_bucket(layout, store, guild, multiplier)?;
    let owner = memory::read_usize(value + layout.owner)? as u64 == user;
    let member = read_member(layout, end, guild, user, multiplier);
    Some(Author { owner, member })
}

fn read_member(layout: &Layout, end: usize, guild: u64, user: u64, multiplier: u64) -> Option<Member> {
    // The member: an index map of entries (pointer +8, length +0x10) and a
    // table of indexes into them (+0x18, mask +0x20), hashed with +0x38.
    let map = memory::read(end - layout.members, 0x40)?;
    let (entries, len) = (word(&map, 8)? as usize, word(&map, 0x10)? as usize);
    if len == 0 || len > 10_000_000 {
        return None;
    }
    let entry_of = |index: usize| entries + index * layout.member_entry;
    let keyed = |index: usize| memory::read_usize(entry_of(index) + layout.member_key) == Some(user as usize);
    let entry = if len == 1 {
        keyed(0).then(|| entry_of(0))?
    } else {
        let (ctrl, mask, seed) = (word(&map, 0x18)? as usize, word(&map, 0x20)? as usize, word(&map, 0x38)?);
        let mut found = None;
        probe(ctrl, mask, hash(user, seed, multiplier), |slot| {
            let Some(index) = memory::read_usize(ctrl.wrapping_sub((slot + 1) * 8)).filter(|&index| index < len) else {
                return false;
            };
            let hit = keyed(index);
            if hit {
                found = Some(entry_of(index));
            }
            hit
        })?;
        found?
    };
    let ids = memory::read(entry + layout.member_roles, 16)?;
    let (pointer, count) = (word(&ids, 0)? as usize, word(&ids, 8)? as usize);
    if count > 250 {
        return None;
    }
    let ids: Vec<u64> = if count == 0 {
        Vec::new()
    } else {
        memory::read(pointer, count * 8)?.as_chunks::<8>().0.iter().map(|chunk| u64::from_le_bytes(*chunk)).collect()
    };
    let all = read_roles(layout, end)?;
    let everyone = all.iter().find(|role| role.id == guild).map_or(0, |role| role.permissions);
    let mut roles: Vec<Role> = all.into_iter().filter(|role| role.id != guild && ids.contains(&role.id)).collect();
    roles.sort_by(|a, b| b.position.cmp(&a.position).then(a.id.cmp(&b.id)));
    let permissions = roles.iter().fold(everyone, |permissions, role| permissions | role.permissions);
    Some(Member { roles, permissions })
}

/// Every role of the server whose bucket ends at `end`.
fn read_roles(layout: &Layout, end: usize) -> Option<Vec<Role>> {
    let arc = memory::read_usize(end - layout.roles)?;
    let table = memory::read(arc + 0x10, 0x20)?;
    let (ctrl, mask, items) = (word(&table, 0)? as usize, word(&table, 8)? as usize, word(&table, 0x18)? as usize);
    if ctrl < 0x10000 || mask >= 1 << 12 || (mask + 1) & mask != 0 || items > mask + 1 {
        return None;
    }
    let buckets = mask + 1;
    let control = memory::read(ctrl, buckets)?;
    let bytes = memory::read(ctrl - buckets * layout.role_bucket, buckets * layout.role_bucket)?;
    let fields = &layout.role;
    let mut roles = Vec::new();
    for (index, &byte) in control.iter().enumerate() {
        if byte & 0x80 != 0 {
            continue;
        }
        // Bucket `index` is the `index + 1`th before the control bytes.
        let at = (buckets - 1 - index) * layout.role_bucket;
        let bucket = &bytes[at..at + layout.role_bucket];
        let role = &bucket[8..];
        let id = word(role, fields.id)?;
        if word(bucket, 0)? != id {
            continue;
        }
        let name = arc_text(word(role, fields.name)?, word(role, fields.name + 8)?).unwrap_or_default();
        let flag = |offset: usize| role.get(offset).is_some_and(|&byte| byte == 1);
        roles.push(Role {
            id,
            name,
            color: dword(role, fields.color)? & 0xff_ffff,
            position: dword(role, fields.position)? as i32,
            permissions: word(role, fields.permissions)?,
            hoist: flag(fields.hoist),
            managed: flag(fields.managed),
            mentionable: flag(fields.mentionable),
        });
    }
    Some(roles)
}

// ---------------------------------------------------------------------------
// Servers, for `protoncord.channels`

/// A server as Phoenix's client state holds it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Guild {
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) owner: u64,
    pub(crate) icon: Option<String>,
    pub(crate) description: Option<String>,
    pub(crate) vanity_url_code: Option<String>,
    pub(crate) premium_tier: Option<u8>,
    pub(crate) premium_subscription_count: Option<u32>,
    pub(crate) verification_level: Option<u8>,
    /// Every role, `@everyone` included, highest first.
    pub(crate) roles: Vec<Role>,
    /// How many members Phoenix has loaded.
    pub(crate) members_loaded: usize,
}

/// The servers' table: its control bytes, mask, seed and the multiplier.
fn guild_table(layout: &Layout, store: usize) -> Option<(usize, usize, u64, u64)> {
    let multiplier = memory::read_usize(memory::read_usize(layout.multiplier)?)? as u64;
    let table = memory::read(store + layout.guilds, 0x28)?;
    Some((word(&table, 0)? as usize, word(&table, 8)? as usize, word(&table, 0x20)?, multiplier))
}

/// Where server `guild`'s bucket ends, checked by the ID in its properties.
fn guild_end(layout: &Layout, store: usize, guild: u64) -> Option<usize> {
    let (ctrl, mask, seed, multiplier) = guild_table(layout, store)?;
    let bucket_of = |index: usize| ctrl.wrapping_sub((index + 1) * layout.guild_bucket);
    let index = probe(ctrl, mask, hash(guild, seed, multiplier), |index| {
        memory::read_usize(bucket_of(index)) == Some(guild as usize)
    })?;
    let bucket = bucket_of(index);
    (memory::read_usize(bucket + 8 + layout.guild_id)? as u64 == guild).then_some(bucket + layout.guild_bucket)
}

/// An `Option<String>` as the server's properties keep one: capacity (`-1`
/// for none), pointer, length.
fn optional_text(at: usize) -> Option<String> {
    let parts = memory::read(at, 24)?;
    let (capacity, pointer, length) = (word(&parts, 0)?, word(&parts, 8)? as usize, word(&parts, 16)? as usize);
    if capacity >= 1 << 63 || pointer < 0x10000 || length > 4096 {
        return None;
    }
    String::from_utf8(memory::read(pointer, length)?).ok()
}

/// What the client state at `store` holds of server `guild`.
pub(crate) fn guild(store: usize, guild: u64) -> Option<Guild> {
    let layout = LAYOUT.get()?;
    let end = guild_end(layout, store, guild)?;
    let value = end - layout.guild_bucket + 8;
    let fields = &layout.properties;
    let name = memory::read(value + fields.name, 16)?;
    let name = arc_text(word(&name, 0)?, word(&name, 8)?).unwrap_or_default();
    let byte = |offset: Option<usize>| offset.and_then(|offset| memory::read(value + offset, 1)).map(|byte| byte[0]);
    let premium_subscription_count = fields.premium_subscription_count.and_then(|offset| {
        let option = memory::read(value + offset, 8)?;
        (dword(&option, 0)? == 1).then(|| dword(&option, 4)).flatten()
    });
    let mut roles = read_roles(layout, end).unwrap_or_default();
    roles.sort_by(|a, b| b.position.cmp(&a.position).then(a.id.cmp(&b.id)));
    let members_loaded = memory::read(end - layout.members, 0x18)
        .and_then(|map| word(&map, 0x10))
        .filter(|&count| count < 10_000_000)
        .unwrap_or(0) as usize;
    Some(Guild {
        id: guild,
        name,
        owner: memory::read_usize(value + layout.owner)? as u64,
        icon: fields.icon.and_then(|offset| optional_text(value + offset)),
        description: fields.description.and_then(|offset| optional_text(value + offset)),
        vanity_url_code: fields.vanity_url_code.and_then(|offset| optional_text(value + offset)),
        premium_tier: byte(fields.premium_tier),
        premium_subscription_count,
        verification_level: byte(fields.verification_level),
        roles,
        members_loaded,
    })
}

/// Every server in the client state at `store`: its ID and name.
pub(crate) fn guilds(store: usize) -> Vec<(u64, String)> {
    let Some(layout) = LAYOUT.get() else { return Vec::new() };
    let Some((ctrl, mask, _, _)) = guild_table(layout, store) else { return Vec::new() };
    if ctrl < 0x10000 || mask >= 1 << 14 || (mask + 1) & mask != 0 {
        return Vec::new();
    }
    let Some(control) = memory::read(ctrl, mask + 1) else { return Vec::new() };
    let mut found = Vec::new();
    for (index, &byte) in control.iter().enumerate() {
        if byte & 0x80 != 0 {
            continue;
        }
        let bucket = ctrl.wrapping_sub((index + 1) * layout.guild_bucket);
        let Some(id) = memory::read_usize(bucket).map(|id| id as u64) else { continue };
        if memory::read_usize(bucket + 8 + layout.guild_id) != Some(id as usize) {
            continue;
        }
        let name = memory::read(bucket + 8 + layout.properties.name, 16)
            .and_then(|name| arc_text(word(&name, 0)?, word(&name, 8)?))
            .unwrap_or_default();
        found.push((id, name));
    }
    found.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()).then(a.0.cmp(&b.0)));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_hash_as_phoenix_does() {
        // (key ^ seed) * K, the halves XORed.
        assert_eq!(hash(0, 0, 5), 0);
        assert_eq!(hash(3, 1, 3), 6);
        // 2 * 2^63 is 2^64: the high half is 1, the low 0.
        assert_eq!(hash(3, 1, 1 << 63), 1);
    }

    #[test]
    fn reads_a_member_lookup_inlined_into_the_update() {
        const LENGTH: &[u8] = &[0x4d, 0x8b, 0xa7, 0xd8, 0xfe, 0xff, 0xff]; // mov r12, [r15 - 0x128]
        const ENTRIES: &[u8] = &[0x4d, 0x8b, 0xaf, 0xd0, 0xfe, 0xff, 0xff]; // mov r13, [r15 - 0x130]
        const IS_ONE: &[u8] = &[0x49, 0x83, 0xfc, 0x01]; // cmp r12, 1
        const ONE: &[u8] = &[0x4d, 0x3b, 0xb5, 0xe8, 0, 0, 0]; // cmp r14, [r13 + 0xe8]
        const SEED: &[u8] = &[0x49, 0x8b, 0x8f, 0x00, 0xff, 0xff, 0xff]; // mov rcx, [r15 - 0x100]
        const TABLE: &[u8] = &[0x49, 0x8b, 0x97, 0xe0, 0xfe, 0xff, 0xff]; // mov rdx, [r15 - 0x120]
        const MASK: &[u8] = &[0x4d, 0x8b, 0x87, 0xe8, 0xfe, 0xff, 0xff]; // mov r8, [r15 - 0x118]
        const SCALE: &[u8] = &[0x48, 0x69, 0xf9, 0xf0, 0, 0, 0]; // imul rdi, rcx, 0xf0
        const HASHED: &[u8] = &[0x4d, 0x3b, 0xb4, 0x3d, 0xe8, 0, 0, 0]; // cmp r14, [r13 + rdi + 0xe8]
        const OTHER_KEY: &[u8] = &[0x4d, 0x3b, 0xb4, 0x3d, 0xe0, 0, 0, 0]; // cmp r14, [r13 + rdi + 0xe0]
        let lookup = |parts: &[&[u8]], guild: Register| {
            let body: Vec<Instruction> = code::instructions(&parts.concat(), 0x1000).collect();
            inlined_member_lookup(&body, guild)
        };
        let whole = [LENGTH, ENTRIES, IS_ONE, ONE, SEED, TABLE, MASK, SCALE, HASHED];
        assert_eq!(lookup(&whole, Register::R15), Some((0x138, 0xf0, 0xe8)));
        // Of another map than the server's.
        assert_eq!(lookup(&whole, Register::RBX), None);
        // Every part of the map must be read, and both compares the same key.
        for missing in [0, 1, 3, 4, 5, 6, 7] {
            let parts: Vec<&[u8]> = whole.iter().enumerate().filter(|&(at, _)| at != missing).map(|(_, part)| *part).collect();
            assert_eq!(lookup(&parts, Register::R15), None, "without part {missing}");
        }
        assert_eq!(lookup(&[LENGTH, ENTRIES, IS_ONE, ONE, SEED, TABLE, MASK, SCALE, OTHER_KEY], Register::R15), None);
    }

    #[test]
    #[ignore = "reads two whole Phoenix builds (about 1.5 GB at its peak); run with --ignored"]
    fn finds_the_member_layout_in_every_build() {
        let mut paths: Vec<(bool, std::path::PathBuf)> = protoncord_hook::builds::all()
            .into_iter()
            .filter(|(target, _)| target == "win-x64")
            .map(|(_, path)| (true, path))
            .collect();
        let others: Vec<std::path::PathBuf> =
            crate::windows_builds().into_iter().filter(|path| !paths.iter().any(|(_, known)| known == path)).collect();
        paths.extend(others.into_iter().map(|path| (false, path)));
        for (reference, path) in paths.into_iter().filter(|(_, path)| path.exists()) {
            let image = Image::open(&path, None).unwrap();
            let sites: Vec<Site> = find(&image);
            eprintln!("{}: {:x?}", path.display(), sites.iter().map(|site| site.as_ref().map(|site| site - image.base())).collect::<Vec<_>>());
            let sites: Vec<usize> = sites.into_iter().collect::<Result<_, _>>().unwrap();
            let layout = layout(&image, &sites).unwrap();
            eprintln!("{layout:x?}");
            // The layouts of the builds this ProtonnCord was made against.
            if !reference {
                continue;
            }
            assert_eq!((layout.member_entry, layout.member_key, layout.member_roles), (0xf0, 0xe8, 0x38));
            assert_eq!((layout.role_bucket, layout.role.id, layout.role.name, layout.role.position), (0x98, 0x20, 0x10, 0x88));
            assert_eq!((layout.role.color, layout.role.permissions, layout.guild_id, layout.owner), (0x84, 0x28, 0x1a8, 0x1b8));
            // 2.0.101652's, 2.0.101989's.
            assert!([0x5510, 0x5fb0].contains(&layout.channels), "{:#x}", layout.channels);
            assert_eq!(layout.channels_bucket, 0x20);
            let properties = layout.properties;
            assert_eq!((properties.name, properties.icon, properties.description), (0x198, Some(0xc0), Some(0x138)));
            assert_eq!((properties.premium_tier, properties.verification_level), (Some(0x1fb), Some(0x1ff)));
            assert_eq!(properties.premium_subscription_count, Some(0x188));
        }
    }
}

