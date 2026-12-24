//! Extend the metadata of a file just written by avif-serialize. Its image item
//! layout stays intact, and all sample offsets move with the resized meta box.
use super::Result;
use craft_media::isobmff::boxes::{BoxIter, BoxRef};

const XMP_ID: u16 = 4;

fn child<'a>(data: &'a [u8], kind: &[u8; 4]) -> Result<BoxRef<'a>> {
    for item in BoxIter::new(data) {
        let item = item?;
        if &item.kind.0 == kind {
            return Ok(item);
        }
    }
    Err(format!("encoded AVIF missing {}", String::from_utf8_lossy(kind)).into())
}

fn pack(kind: &[u8; 4], payload: &[u8]) -> Result<Vec<u8>> {
    let size = u32::try_from(payload.len() + 8)?;
    let mut out = Vec::with_capacity(size as usize);
    out.extend(size.to_be_bytes());
    out.extend(kind);
    out.extend(payload);
    Ok(out)
}

fn add_properties(data: &[u8], icc: &[u8]) -> Result<Vec<u8>> {
    let ipco = child(data, b"ipco")?;
    let mut properties = ipco.payload.to_vec();
    let count = BoxIter::new(&properties)
        .collect::<std::result::Result<Vec<_>, _>>()?
        .len();
    let index = u8::try_from(count + 1)?;
    if index >= 128 {
        return Err("too many encoded AVIF properties".into());
    }
    properties.extend(pack(b"colr", &[b"prof".as_slice(), icc].concat())?);
    let mut associations = child(data, b"ipma")?.payload.to_vec();
    // Version 0, flags 0, entry count, primary item ID, association count.
    if associations.get(..4) != Some(&[0; 4]) || associations.get(8..10) != Some(&[0, 1]) {
        return Err("unexpected AVIF property association layout".into());
    }
    let len = usize::from(associations[10]);
    associations[10] += 1;
    associations.insert(11 + len, index);
    let mut result = pack(b"ipco", &properties)?;
    result.extend(pack(b"ipma", &associations)?);
    pack(b"iprp", &result)
}

pub fn attach(file: Vec<u8>, icc: Option<&[u8]>, xmp: Option<&str>) -> Result<Vec<u8>> {
    if icc.is_none() && xmp.is_none() {
        return Ok(file);
    }
    let meta = child(&file, b"meta")?;
    let media = child(&file, b"mdat")?;
    let new_header = &meta.payload[..4];
    let mut metadata = new_header.to_vec();
    let mut location = None;
    let mut have_refs = false;
    for item in BoxIter::new(&meta.payload[4..]) {
        let item = item?;
        let mut payload = item.payload.to_vec();
        if &item.kind.0 == b"iprp"
            && let Some(icc) = icc
        {
            metadata.extend(add_properties(item.payload, icc)?);
            continue;
        }
        match &item.kind.0 {
            b"iinf" if xmp.is_some() => {
                let count = u16::from_be_bytes(payload[4..6].try_into()?);
                payload[4..6].copy_from_slice(&(count + 1).to_be_bytes());
                let mut entry = vec![2, 0, 0, 0];
                entry.extend(XMP_ID.to_be_bytes());
                entry.extend(b"\0\0mimeXMP\0application/rdf+xml\0\0");
                payload.extend(pack(b"infe", &entry)?);
            }
            b"iref" => {
                have_refs = true;
                if xmp.is_some() {
                    payload.extend(xmp_reference()?);
                }
            }
            b"iloc" => {
                if let Some(xmp) = xmp {
                    let count = u16::from_be_bytes(payload[6..8].try_into()?);
                    payload[6..8].copy_from_slice(&(count + 1).to_be_bytes());
                    payload.extend(XMP_ID.to_be_bytes());
                    payload.extend([0, 0, 0, 1]);
                    payload.extend(u32::try_from(media.end())?.to_be_bytes());
                    payload.extend(u32::try_from(xmp.len())?.to_be_bytes());
                }
                location = Some(metadata.len() + 8);
            }
            _ => {}
        }
        metadata.extend(pack(&item.kind.0, &payload)?);
    }
    if xmp.is_some() && !have_refs {
        metadata.extend(pack(b"iref", &[&[0; 4][..], &xmp_reference()?].concat())?);
    }
    let mut at = location.ok_or("encoded AVIF has no item offsets")?;
    let shift = u32::try_from(metadata.len() - meta.payload.len())?;
    // avif-serialize uses version 0 with 32-bit absolute offsets and lengths.
    if metadata[at..at + 6] != [0, 0, 0, 0, 0x44, 0] {
        return Err("unexpected encoded AVIF item locations".into());
    }
    let count = u16::from_be_bytes(metadata[at + 6..at + 8].try_into()?);
    at += 8;
    for _ in 0..count {
        let extents = u16::from_be_bytes(metadata[at + 4..at + 6].try_into()?);
        at += 6;
        for _ in 0..extents {
            let offset = u32::from_be_bytes(metadata[at..at + 4].try_into()?);
            metadata[at..at + 4].copy_from_slice(
                &offset
                    .checked_add(shift)
                    .ok_or("AVIF offset overflow")?
                    .to_be_bytes(),
            );
            at += 8;
        }
    }
    let mut result = file[..meta.offset].to_vec();
    result.extend(pack(b"meta", &metadata)?);
    let bytes = xmp.unwrap_or("").as_bytes();
    result.extend(u32::try_from(media.payload.len() + bytes.len() + 8)?.to_be_bytes());
    result.extend(b"mdat");
    result.extend(media.payload);
    result.extend(bytes);
    Ok(result)
}

fn xmp_reference() -> Result<Vec<u8>> {
    let [high, low] = XMP_ID.to_be_bytes();
    pack(b"cdsc", &[high, low, 0, 1, 0, 1])
}
