//! The pictures of a note for an AI: `read_note` lists them, `read_images`
//! sends them as they are on disk.

use std::{
    collections::HashMap,
    fs::File,
    io::{self, Cursor, Read, Seek, SeekFrom},
    path::Path,
    sync::Arc,
};

use marklore_core::{
    export::base64_encode,
    images::{DataMime, ImageHeader, ImageSource, MAX_IMAGE_SOURCE_LEN, image_header, resolve_editor_image_source},
    note_images::{NoteImage, note_images},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    library::{Access, Refused},
    store::Result,
    tools::{open_note, text_block},
};

/// 5 MB of base64, the most one picture may have on Amazon Bedrock (10 MB on
/// the Claude API): platform.claude.com/docs/en/build-with-claude/vision
const MAX_BYTES: u64 = 3_750_000;
/// The most pixels a side the Claude API takes; same page.
const MAX_SIDE: u32 = 8000;
/// A picture costs a token for every patch of this many pixels a side; same page.
const PATCH_SIDE: u32 = 28;
/// The most a picture costs, however large (standard resolution); same page.
const MAX_PICTURE_TOKENS: u32 = 1568;
/// The size of a tool's answer above which Claude Code warns:
/// code.claude.com/docs/en/mcp. Several of the costliest pictures fit in it,
/// so an answer always has room for one.
const ANSWER_TOKENS: u32 = 10_000;
/// The most bytes the pictures named in one answer take: their addresses,
/// descriptions and why they cannot be shown. Some 300 pictures of a common
/// note; the answer says how many were left out.
const MAX_NAMED_BYTES: usize = 64 * 1024;

trait ReadSeek: Read + Seek {}
impl<T: Read + Seek> ReadSeek for T {}

struct Picture {
    content: Box<dyn ReadSeek>,
    mime: DataMime,
    width: u32,
    height: u32,
    bytes: u64,
}

impl Picture {
    /// Opens the picture `src` of the note file `note`, or says why it cannot be shown.
    fn open(access: &Access, note: &Path, src: &str) -> std::result::Result<Self, String> {
        let mut content: Box<dyn ReadSeek> = match resolve_editor_image_source(note, src) {
            ImageSource::DataUri { bytes, .. } => Box::new(Cursor::new(bytes)),
            ImageSource::Local(path) => Box::new(open_image_file(access, &path)?),
            ImageSource::RemoteDisabled { .. } => {
                return Err("It is a web address; Marklore loads nothing from the web.".into());
            }
            ImageSource::Invalid { reason } => {
                return Err(match data_type(src) {
                    Some(kind) => format!("{reason} ({kind})"),
                    None => reason.into(),
                });
            }
        };
        let bytes = content.seek(SeekFrom::End(0)).map_err(unreadable)?;
        if bytes > MAX_BYTES {
            return Err(format!("It is too large: {bytes} bytes (at most {MAX_BYTES} bytes)."));
        }
        let (mime, (width, height)) = match image_header(&mut content).map_err(unreadable)? {
            ImageHeader::Raster { mime, size: Some(size) } => (mime, size),
            ImageHeader::Raster { mime, size: None } => {
                return Err(format!("The {} file is cut short or damaged.", mime.as_str()));
            }
            ImageHeader::Other(kind) => {
                return Err(format!("{kind} is not supported, only PNG, JPEG, GIF and WebP."));
            }
            ImageHeader::Unknown => {
                return Err("Its content is not a PNG, JPEG, GIF or WebP picture.".into());
            }
        };
        if width.max(height) > MAX_SIDE {
            return Err(format!(
                "It is too large: {width} x {height} pixels, {bytes} bytes (at most {MAX_SIDE} pixels a side and {MAX_BYTES} bytes)."
            ));
        }
        Ok(Self { content, mime, width, height, bytes })
    }

    /// The bytes that were checked when it was opened: a file cut short or
    /// rewritten since then sends nothing.
    fn read(&mut self) -> std::result::Result<Vec<u8>, String> {
        let mut data = vec![0; self.bytes as usize];
        self.content.seek(SeekFrom::Start(0)).map_err(unreadable)?;
        self.content.read_exact(&mut data).map_err(unreadable)?;
        let header = image_header(&mut Cursor::new(&data)).map_err(unreadable)?;
        if header != (ImageHeader::Raster { mime: self.mime, size: Some((self.width, self.height)) }) {
            return Err("It changed while it was read.".into());
        }
        Ok(data)
    }

    fn tokens(&self) -> u32 {
        (self.width.div_ceil(PATCH_SIDE) * self.height.div_ceil(PATCH_SIDE)).min(MAX_PICTURE_TOKENS)
    }
}

fn unreadable(error: io::Error) -> String {
    format!("It cannot be read: {}.", error.kind())
}

/// Opens an image file by the rule for notes. Where it is comes before
/// whether it is there, so an answer tells nothing about other folders.
fn open_image_file(access: &Access, path: &Path) -> std::result::Result<File, String> {
    match access.open_checked(path) {
        Ok((file, _, _)) => Ok(file),
        Err(Refused::Closed) => {
            Err("It is outside the libraries opened to AI, or in a hidden or excluded folder.".into())
        }
        Err(Refused::Missing) => Err("There is no such file.".into()),
        Err(Refused::Folder) => Err("It is a folder.".into()),
    }
}

/// The media type of a data URI, unless it is longer than an address may be.
fn data_type(src: &str) -> Option<&str> {
    let src = src.trim();
    let rest = src.get(..5)?.eq_ignore_ascii_case("data:").then(|| &src[5..])?;
    let kind = rest.split_once([';', ','])?.0;
    (kind.len() <= MAX_IMAGE_SOURCE_LEN).then_some(kind)
}

/// `src` as the note has it; a data URI as its type and size, and an address
/// too long to be one as its size.
fn source(src: &str) -> String {
    match data_type(src) {
        Some(kind) => format!("data:{kind} ({} characters)", src.chars().count()),
        None if src.len() > MAX_IMAGE_SOURCE_LEN => format!("an address of {} characters", src.chars().count()),
        None => src.into(),
    }
}

/// The bytes `value` takes as an entry of a list of an answer, which is
/// indented by four spaces.
fn listed_bytes(value: &Value) -> usize {
    format!("{value:#}").lines().map(|line| line.len() + "    ,\n".len()).sum()
}

/// Adds what `read_note` says about the pictures in `text`, if there are any.
pub(crate) fn describe(answer: &mut Value, access: &Access, note: &Path, text: &str) {
    let pictures = note_images(text);
    let mut images = Vec::new();
    let mut any_shown = false;
    // By address: the uses of one definition share its source.
    let mut opened = HashMap::<*const str, (String, Value)>::new();
    let mut named = 0;
    for (index, NoteImage { line, src, alt }) in (1usize..).zip(&pictures) {
        let (address, found) = opened.entry(Arc::as_ptr(src)).or_insert_with(|| {
            let found = match Picture::open(access, note, src) {
                Ok(Picture { mime, width, height, bytes, .. }) => {
                    json!({"mime": mime.as_str(), "width": width, "height": height, "bytes": bytes})
                }
                Err(reason) => json!({"unavailable": reason}),
            };
            (source(src), found)
        });
        let mut image = json!({"index": index, "line": line, "src": address, "alt": alt});
        for (key, value) in found.as_object().into_iter().flatten() {
            image[key] = value.clone();
        }
        named += listed_bytes(&image);
        if named > MAX_NAMED_BYTES {
            answer["images_left_out"] = json!(pictures.len() - images.len());
            break;
        }
        any_shown |= found.get("mime").is_some();
        images.push(image);
    }
    if !images.is_empty() {
        answer["images"] = json!(images);
    }
    if any_shown {
        answer["next"] = json!(
            "The text does not show the pictures: when the task depends on what one shows, look at it with read_images."
        );
    }
}

fn wanted(images: Option<&Value>, note: &str, count: usize) -> Result<Vec<usize>> {
    let Some(images) = images else {
        return Ok((1..=count).collect());
    };
    let images = images
        .as_array()
        .filter(|images| !images.is_empty())
        .ok_or("images must be a list of picture indexes from read_note.")?;
    let mut wanted = Vec::new();
    for value in images {
        let index = value
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
            .filter(|index| (1..=count).contains(index))
            .ok_or_else(|| match count {
                0 => format!("{note} has no pictures."),
                _ => format!("{note} has no picture {value}; its pictures are 1 to {count}."),
            })?;
        if !wanted.contains(&index) {
            wanted.push(index);
        }
    }
    Ok(wanted)
}

pub(crate) fn read_images(access: &Access, args: &Value) -> Result<Vec<Value>> {
    let (note, content) = open_note(access, args)?;
    let images = note_images(content.prepared.text());
    let wanted = wanted(args.get("images"), &note.name, images.len())?;
    let mut shown = Vec::new();
    let mut skipped = Vec::new();
    let mut remaining: &[usize] = &[];
    let mut blocks = Vec::new();
    let mut sent = HashMap::<[u8; 32], usize>::new();
    // By address, as in `describe`: the index it was sent as, or why it was not.
    let mut opened = HashMap::<*const str, (String, Option<std::result::Result<usize, String>>)>::new();
    let mut tokens = 0;
    let mut named = 0;
    for (at, &index) in wanted.iter().enumerate() {
        let NoteImage { line, src, alt } = &images[index - 1];
        let (address, opening) = opened.entry(Arc::as_ptr(src)).or_insert_with(|| (source(src), None));
        let mut caption = format!("Picture {index}, line {line}, {address}, ");
        if alt.is_empty() {
            caption.push_str("no description");
        } else {
            caption.push_str(&format!("description: {alt}"));
        }
        let shown_bytes = listed_bytes(&json!(index));
        let mut fresh = None;
        // One that fits in no answer is not opened, so none is sent as its copy.
        let outcome = if caption.len() + shown_bytes > MAX_NAMED_BYTES {
            Err("Its description is too long.")
        } else {
            opening
                .get_or_insert_with(|| {
                    let mut picture = Picture::open(access, &note.file, src)?;
                    let data = picture.read()?;
                    let first = *sent.entry(Sha256::digest(&data).into()).or_insert(index);
                    if first == index {
                        fresh = Some((picture, data));
                    }
                    Ok(first)
                })
                .as_ref()
                .map_err(String::as_str)
        };
        let first = match outcome {
            Ok(first) => first,
            Err(reason) => {
                let entry = json!({"index": index, "reason": reason});
                named += listed_bytes(&entry);
                if named > MAX_NAMED_BYTES {
                    remaining = &wanted[at..];
                    break;
                }
                skipped.push(entry);
                continue;
            }
        };
        if fresh.is_none() {
            caption.push_str(&format!("\nThe same picture as {first}, sent above."));
        }
        let cost = fresh.as_ref().map_or(0, |(picture, _)| picture.tokens());
        named += caption.len() + shown_bytes;
        if tokens + cost > ANSWER_TOKENS || named > MAX_NAMED_BYTES {
            remaining = &wanted[at..];
            break;
        }
        tokens += cost;
        blocks.push(text_block(caption));
        if let Some((picture, data)) = fresh {
            blocks.push(json!({"type": "image", "data": base64_encode(&data), "mimeType": picture.mime.as_str()}));
        }
        shown.push(index);
    }
    // The indexes still to come are named twice, in `remaining` and `next`.
    let fit = remaining
        .iter()
        .take_while(|index| {
            named += 2 * listed_bytes(&json!(index));
            named <= MAX_NAMED_BYTES
        })
        .count();
    let (remaining, left_out) = remaining.split_at(fit);
    let mut answer = json!({
        "note": note.name,
        "version": content.version(),
        "shown": shown,
        "skipped": skipped,
        "remaining": remaining,
    });
    let mut next = Vec::new();
    if !remaining.is_empty() {
        next.push(format!("Call read_images with images {remaining:?} to see the rest."));
    }
    if let Some(first) = left_out.first() {
        answer["left_out"] = json!(left_out.len());
        next.push(format!(
            "{} pictures are not named in this answer, from picture {first} on: call read_images with their indexes.",
            left_out.len()
        ));
    }
    if !next.is_empty() {
        answer["next"] = json!(next.join(" "));
    }
    blocks.insert(0, text_block(serde_json::to_string_pretty(&answer)?));
    Ok(blocks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    #[test]
    fn a_long_address_is_told_by_its_size() {
        let long = "a".repeat(MAX_IMAGE_SOURCE_LEN + 1);
        assert_eq!(source(&long[1..]), long[1..]);
        assert_eq!(source(&long), "an address of 8193 characters");
        // A data URI whose type is as long names no type, here or in a reason.
        assert_eq!(source(&format!("data:{long},x")), "an address of 8200 characters");
        assert_eq!(source("data:image/png;base64,AAAA"), "data:image/png (26 characters)");
    }

    #[test]
    fn the_pictures_an_answer_names_have_one_limit_and_it_says_how_many_are_left_out() -> Result<()> {
        const USES: usize = 2000;
        let dir = tempfile::tempdir()?;
        let notes = crate::library::real(dir.path())?.join("Notes");
        std::fs::create_dir(&notes)?;
        let file = notes.join("Uses.md");
        let text = format!("{}\n\n[far]: {}\n", "![x][far]\n".repeat(USES), "a".repeat(100_000));
        std::fs::write(&file, &text)?;
        let store = Store::new(notes.with_file_name("data"));
        store.write_access(&json!({"libraries": [{"path": notes}]}))?;
        let access = Access::load(&store)?;

        let mut answer = json!({});
        describe(&mut answer, &access, &file, &text);
        let images = answer["images"].as_array().unwrap();
        assert!(images.len() > 100, "{}", images.len());
        assert_eq!(images[1]["src"], "an address of 100000 characters");
        assert_eq!(answer["images_left_out"], json!(USES - images.len()));
        assert!(format!("{answer:#}").len() < MAX_NAMED_BYTES + 100);

        let read = |args: Value| -> Result<Value> {
            let blocks = read_images(&access, &args)?;
            assert_eq!(blocks.len(), 1);
            let text = blocks[0]["text"].as_str().unwrap();
            assert!(text.len() < MAX_NAMED_BYTES + 1000, "{}", text.len());
            Ok(serde_json::from_str(text)?)
        };
        let answer = read(json!({"note": "Notes/Uses.md"}))?;
        let count = |key: &str| answer[key].as_array().unwrap().len();
        assert!(count("skipped") > 100);
        let left_out = answer["left_out"].as_u64().unwrap() as usize;
        assert_eq!(count("skipped") + count("remaining") + left_out, USES);
        let first = USES - left_out + 1;
        assert!(answer["next"].as_str().unwrap().contains(&format!("from picture {first} on")), "{}", answer["next"]);
        // Asked for by its index it is answered, and nothing is left out.
        let answer = read(json!({"note": "Notes/Uses.md", "images": [first]}))?;
        assert_eq!(answer["skipped"][0]["index"], json!(first));
        assert!(answer.get("left_out").is_none());

        // A description too long for any answer holds up no other picture.
        std::fs::write(&file, format!("![{}](a.png)\n\n![b](b.png)\n", "x".repeat(MAX_NAMED_BYTES)))?;
        let answer = read(json!({"note": "Notes/Uses.md"}))?;
        assert_eq!(
            answer["skipped"],
            json!([
                {"index": 1, "reason": "Its description is too long."},
                {"index": 2, "reason": "There is no such file."}
            ])
        );
        Ok(())
    }

    #[test]
    fn a_picture_changed_after_its_check_is_not_sent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        // Canonical, as Marklore opens a library root.
        let notes = crate::library::real(dir.path())?.join("Notes");
        std::fs::create_dir(&notes)?;
        let png = |width: u8| [b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR\0\0\0".as_slice(), &[width, 0, 0, 0, 1], &[0; 5]].concat();
        let file = notes.join("a.png");
        std::fs::write(&file, png(2))?;
        let store = Store::new(notes.with_file_name("data"));
        store.write_access(&json!({"libraries": [{"path": notes}]}))?;
        let access = Access::load(&store)?;
        let note = notes.join("Note.md");
        let mut picture = Picture::open(&access, &note, "a.png")?;
        assert_eq!(picture.read()?, png(2));
        std::fs::write(&file, png(3))?;
        assert_eq!(picture.read().err().as_deref(), Some("It changed while it was read."));
        let mut picture = Picture::open(&access, &note, "a.png")?;
        std::fs::write(&file, &png(3)[..20])?;
        assert_eq!(picture.read().err().as_deref(), Some("It cannot be read: unexpected end of file."));
        Ok(())
    }
}
