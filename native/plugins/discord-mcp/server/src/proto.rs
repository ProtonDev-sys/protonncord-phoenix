//! The server bar as Discord keeps it: in the `guild_folders` part of the
//! user's settings, which Discord syncs as a protobuf message. It is read
//! as far as needed, written back the same otherwise, and never changed
//! when it is stored in a way this code would not write itself.

/// What a protobuf field holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wire {
    /// Wire type 0.
    Varint(u64),
    /// Wire types 1 (8 bytes), 2 (any length) and 5 (4 bytes).
    Bytes(Vec<u8>),
}

/// One field of a protobuf message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub field: u64,
    pub wire: u8,
    pub value: Wire,
}

impl Field {
    pub fn varint(field: u64, value: u64) -> Self {
        Self { field, wire: 0, value: Wire::Varint(value) }
    }

    pub fn bytes(field: u64, value: Vec<u8>) -> Self {
        Self { field, wire: 2, value: Wire::Bytes(value) }
    }

    /// A message of `inner` as this field.
    pub fn wrapped(field: u64, inner: &[Field]) -> Self {
        Self::bytes(field, write(inner))
    }

    fn held(&self) -> &[u8] {
        match &self.value {
            Wire::Bytes(bytes) => bytes,
            Wire::Varint(_) => &[],
        }
    }
}

const UNEXPECTED: &str = "the settings Discord sent are not what ProtonnCord expects";
const SHORT: &str = "the settings Discord sent are cut short";

fn varint(bytes: &[u8], at: &mut usize) -> Result<u64, String> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *bytes.get(*at).ok_or(UNEXPECTED)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
    }
    Err(UNEXPECTED.to_owned())
}

/// The fields of a protobuf message.
pub fn read(bytes: &[u8]) -> Result<Vec<Field>, String> {
    let mut fields = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        let key = varint(bytes, &mut at)?;
        let (field, wire) = (key >> 3, (key & 7) as u8);
        if field == 0 {
            return Err(UNEXPECTED.to_owned());
        }
        let value = match wire {
            0 => Wire::Varint(varint(bytes, &mut at)?),
            1 | 2 | 5 => {
                let length = match wire {
                    1 => 8,
                    5 => 4,
                    _ => usize::try_from(varint(bytes, &mut at)?).map_err(|_| SHORT)?,
                };
                let end = at.checked_add(length).filter(|end| *end <= bytes.len()).ok_or(SHORT)?;
                at = end;
                Wire::Bytes(bytes[end - length..end].to_vec())
            }
            _ => return Err(UNEXPECTED.to_owned()),
        };
        fields.push(Field { field, wire, value });
    }
    Ok(fields)
}

fn push_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// `fields` as a protobuf message.
pub fn write(fields: &[Field]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        push_varint(&mut out, field.field << 3 | u64::from(field.wire));
        match &field.value {
            Wire::Varint(value) => push_varint(&mut out, *value),
            Wire::Bytes(bytes) => {
                if field.wire == 2 {
                    push_varint(&mut out, bytes.len() as u64);
                }
                out.extend_from_slice(bytes);
            }
        }
    }
    out
}

/// The field of the user's settings that holds the server bar.
pub const FOLDERS_FIELD: u64 = 14;

/// One place in the server bar: a folder, or a server outside folders.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    /// The servers, as their IDs.
    pub guild_ids: Vec<String>,
    /// A folder's ID; a server outside folders has none.
    pub id: Option<String>,
    pub name: Option<String>,
    pub color: Option<u64>,
    /// What else Discord keeps of it, written back as it was read.
    pub extra: Vec<Field>,
}

impl Entry {
    /// A server outside folders.
    pub fn loose(guild: &str) -> Self {
        Self { guild_ids: vec![guild.to_owned()], ..Self::default() }
    }
}

/// The server bar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bar {
    pub entries: Vec<Entry>,
    /// Every server in the order of the bar, where Discord keeps that too.
    pub positions: Option<Vec<String>>,
    pub extra: Vec<Field>,
}

fn fixed64s(bytes: &[u8]) -> impl Iterator<Item = String> + '_ {
    bytes.chunks_exact(8).map(|chunk| u64::from_le_bytes(chunk.try_into().expect("eight bytes")).to_string())
}

fn fixed64_bytes(ids: &[String]) -> Vec<u8> {
    ids.iter().flat_map(|id| id.parse::<u64>().unwrap_or(0).to_le_bytes()).collect()
}

/// The first field 1 of the message in `bytes`.
fn first(bytes: &[u8]) -> Result<Option<Field>, String> {
    Ok(read(bytes)?.into_iter().find(|field| field.field == 1))
}

/// The server bar out of the `guild_folders` part of the user's settings.
pub fn folders_read(bytes: &[u8]) -> Result<Bar, String> {
    let mut bar = Bar::default();
    for part in read(bytes)? {
        match (part.field, part.wire) {
            (1, 2) => {
                let mut entry = Entry::default();
                for inner in read(part.held())? {
                    match (inner.field, inner.wire) {
                        (1, 1 | 2) => entry.guild_ids.extend(fixed64s(inner.held())),
                        (2, 2) => {
                            let id = match first(inner.held())?.map(|field| field.value) {
                                Some(Wire::Varint(id)) => id,
                                _ => 0,
                            };
                            entry.id = Some((id as i64).to_string());
                        }
                        (3, 2) => {
                            let name = first(inner.held())?.map(|field| String::from_utf8_lossy(field.held()).into_owned());
                            entry.name = Some(name.unwrap_or_default());
                        }
                        (4, 2) => {
                            entry.color = Some(match first(inner.held())?.map(|field| field.value) {
                                Some(Wire::Varint(color)) => color,
                                _ => 0,
                            });
                        }
                        _ => entry.extra.push(inner),
                    }
                }
                bar.entries.push(entry);
            }
            (2, 1 | 2) => bar.positions.get_or_insert_with(Vec::new).extend(fixed64s(part.held())),
            _ => bar.extra.push(part),
        }
    }
    Ok(bar)
}

/// The server bar as Discord keeps it.
pub fn folders_write(bar: &Bar) -> Vec<u8> {
    let mut parts: Vec<Field> = bar
        .entries
        .iter()
        .map(|entry| {
            let mut inner = Vec::new();
            if !entry.guild_ids.is_empty() {
                inner.push(Field::bytes(1, fixed64_bytes(&entry.guild_ids)));
            }
            if let Some(id) = &entry.id {
                // A value that is zero or empty is a message with nothing in it.
                let id = id.parse::<i64>().unwrap_or(0) as u64;
                inner.push(Field::wrapped(2, &if id == 0 { vec![] } else { vec![Field::varint(1, id)] }));
            }
            if let Some(name) = &entry.name {
                inner.push(Field::wrapped(3, &if name.is_empty() { vec![] } else { vec![Field::bytes(1, name.clone().into_bytes())] }));
            }
            if let Some(color) = entry.color {
                inner.push(Field::wrapped(4, &if color == 0 { vec![] } else { vec![Field::varint(1, color)] }));
            }
            inner.extend(entry.extra.iter().cloned());
            Field::wrapped(1, &inner)
        })
        .collect();
    if let Some(positions) = bar.positions.as_ref().filter(|positions| !positions.is_empty()) {
        parts.push(Field::bytes(2, fixed64_bytes(positions)));
    }
    parts.extend(bar.extra.iter().cloned());
    write(&parts)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub const A: &str = "100000000000000001";
    pub const B: &str = "100000000000000002";
    pub const C: &str = "100000000000000003";

    pub fn fixed(ids: &[&str]) -> Vec<u8> {
        fixed64_bytes(&ids.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>())
    }

    /// A bar of one loose server, a folder of two, and their order.
    pub fn bar() -> Vec<u8> {
        write(&[
            Field::wrapped(1, &[Field::bytes(1, fixed(&[A]))]),
            Field::wrapped(
                1,
                &[
                    Field::bytes(1, fixed(&[B, C])),
                    Field::wrapped(2, &[Field::varint(1, 77)]),
                    Field::wrapped(3, &[Field::bytes(1, b"Games".to_vec())]),
                    Field::wrapped(4, &[Field::varint(1, 0xff0000)]),
                ],
            ),
            Field::bytes(2, fixed(&[A, B, C])),
        ])
    }

    #[test]
    fn a_message_is_read_and_written_back_the_same() {
        let fields = vec![
            Field::varint(1, 300),
            Field::bytes(2, vec![1, 2, 3]),
            Field { field: 3, wire: 1, value: Wire::Bytes(vec![1, 2, 3, 4, 5, 6, 7, 8]) },
            Field { field: 4, wire: 5, value: Wire::Bytes(vec![9, 8, 7, 6]) },
            Field::varint(15, u64::MAX),
        ];
        let written = write(&fields);
        assert_eq!(&written[..3], &[0x08, 0xac, 0x02]);
        assert_eq!(read(&written).unwrap(), fields);
        assert!(read(&[0x0a, 0x05, 0x01]).unwrap_err().contains("cut short"));
        assert!(read(&[0x0b]).unwrap_err().contains("not what"));
        assert!(read(&[0x00, 0x00]).unwrap_err().contains("not what"));
        assert!(read(&[0x08]).unwrap_err().contains("not what"));
        assert!(read(&[0x08, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]).is_err());
    }

    #[test]
    fn the_bar_is_read_as_discord_stores_it_and_written_back_the_same() {
        let stored = bar();
        let read = folders_read(&stored).unwrap();
        assert_eq!(read.entries.len(), 2);
        assert_eq!(read.entries[0], Entry::loose(A));
        assert_eq!(
            read.entries[1],
            Entry {
                guild_ids: vec![B.into(), C.into()],
                id: Some("77".into()),
                name: Some("Games".into()),
                color: Some(0xff0000),
                extra: vec![]
            }
        );
        assert_eq!(read.positions, Some(vec![A.to_owned(), B.to_owned(), C.to_owned()]));
        assert_eq!(folders_write(&read), stored);
    }

    #[test]
    fn what_is_stored_another_way_is_read_but_does_not_write_back_the_same() {
        // A server as one fixed number, an unknown field, and a folder
        // with neither a name nor a colour.
        let odd = write(&[
            Field::wrapped(1, &[Field { field: 1, wire: 1, value: Wire::Bytes(fixed(&[A])) }, Field::varint(9, 1)]),
            Field::wrapped(1, &[Field::bytes(1, fixed(&[B])), Field::wrapped(2, &[Field::varint(1, 5)])]),
        ]);
        let read = folders_read(&odd).unwrap();
        assert_eq!(read.entries[0].guild_ids, [A]);
        assert_eq!(read.entries[0].extra, [Field::varint(9, 1)]);
        assert_eq!(read.entries[1].id.as_deref(), Some("5"));
        assert_eq!(read.positions, None);
        assert_ne!(folders_write(&read), odd);
        // A folder whose ID, name and colour are empty messages.
        let empty = write(&[Field::wrapped(1, &[Field::bytes(1, fixed(&[A])), Field::wrapped(2, &[]), Field::wrapped(3, &[]), Field::wrapped(4, &[])])]);
        let read = folders_read(&empty).unwrap();
        assert_eq!((read.entries[0].id.as_deref(), read.entries[0].name.as_deref(), read.entries[0].color), (Some("0"), Some(""), Some(0)));
        assert_eq!(folders_write(&read), empty);
    }
}
