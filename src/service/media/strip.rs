//! Removes identifying metadata from uploaded images: EXIF (GPS position,
//! camera make and serial, timestamps), XMP, IPTC and comments.
//!
//! Only the metadata blocks are dropped; the picture's own data is copied as
//! it is, so nothing is re-encoded and quality is unchanged. A JPEG's colour
//! profile and orientation are kept; a PNG's profile goes (see `png`).
//! Anything that doesn't parse cleanly as JPEG, PNG or WebP (an encrypted
//! upload, a truncated file, another format) comes back untouched.
//!
//! A camera's or phone's file name (`PXL_20231105_123456789.jpg`) says when
//! the picture was taken; [`neutral_name`] gives one that doesn't.

use std::sync::LazyLock;

use regex::Regex;

/// The file without its metadata, or `None` when there was none to remove
/// or the file isn't a well-formed JPEG, PNG or WebP.
#[must_use]
pub fn strip_metadata(file: &[u8]) -> Option<Vec<u8>> {
	match file {
		| [0xFF, 0xD8, ..] => jpeg(file),
		| [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, ..] => png(file),
		| [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => webp(file),
		| _ => None,
	}
}

/// JPEG: keeps only what changes how it looks: APP0 (JFIF), APP2 holding
/// the ICC profile, APP14 (Adobe colour transform) and the EXIF orientation,
/// rewritten on its own. Every other APP segment (EXIF, XMP, IPTC, MPF,
/// maker blocks such as GoPro's GPS track in APP6) and comments go, and so
/// does anything after the end of the image: extra pictures and vendor
/// trailers, which carry their own EXIF.
fn jpeg(file: &[u8]) -> Option<Vec<u8>> {
	let mut out = Vec::with_capacity(file.len());
	out.extend_from_slice(&file[..2]);
	let mut pos: usize = 2;
	let mut dropped = false;

	loop {
		if *file.get(pos)? != 0xFF {
			return None;
		}
		let marker = *file.get(pos.checked_add(1)?)?;

		// Fill bytes before a marker.
		if marker == 0xFF {
			pos = pos.checked_add(1)?;
			continue;
		}

		// End of image: whatever follows isn't part of this picture.
		if marker == 0xD9 {
			out.extend_from_slice(&[0xFF, 0xD9]);
			dropped |= file.len() > pos.checked_add(2)?;
			break;
		}

		// Markers without a length.
		if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
			out.extend_from_slice(file.get(pos..pos.checked_add(2)?)?);
			pos = pos.checked_add(2)?;
			continue;
		}

		let len_bytes = file.get(pos.checked_add(2)?..pos.checked_add(4)?)?;
		let len = usize::from(u16::from_be_bytes([len_bytes[0], len_bytes[1]]));
		if len < 2 {
			return None;
		}

		let end = pos.checked_add(2)?.checked_add(len)?;
		let segment = file.get(pos..end)?;
		let payload = &segment[4..];
		let keep = match marker {
			| 0xE0 | 0xEE => true,
			| 0xE2 => payload.starts_with(b"ICC_PROFILE\0"),
			| 0xE1..=0xEF | 0xFE => false,
			| _ => true,
		};
		if keep {
			out.extend_from_slice(segment);
		} else {
			dropped = true;
			if marker == 0xE1
				&& let Some(orientation) = exif_orientation(payload)
			{
				out.extend_from_slice(&orientation_only(orientation));
			}
		}
		pos = end;

		// Start of scan: entropy-coded data up to the next real marker, which
		// may be another scan (progressive) or the end of the image.
		if marker == 0xDA {
			let mut i = pos;
			loop {
				let Some(ff) = file.get(i..)?.iter().position(|&b| b == 0xFF) else {
					// No end marker: the rest is image data.
					out.extend_from_slice(&file[pos..]);
					return dropped.then_some(out);
				};
				i = i.checked_add(ff)?;
				match file.get(i.checked_add(1)?) {
					| Some(0x00 | 0xD0..=0xD7) => i = i.checked_add(2)?,
					| Some(0xFF) => i = i.checked_add(1)?,
					| Some(_) => break,
					| None => {
						out.extend_from_slice(&file[pos..]);
						return dropped.then_some(out);
					},
				}
			}
			out.extend_from_slice(&file[pos..i]);
			pos = i;
		}
	}

	dropped.then_some(out)
}

/// The EXIF orientation (tag 0x0112 in the first IFD), when it isn't the
/// default 1.
fn exif_orientation(app1: &[u8]) -> Option<u16> {
	let tiff = app1.strip_prefix(b"Exif\0\0")?;
	let big = match tiff.get(..4)? {
		| b"MM\0*" => true,
		| b"II*\0" => false,
		| _ => return None,
	};
	let u16_at = |at: usize| -> Option<u16> {
		let b = tiff.get(at..at.checked_add(2)?)?;
		Some(if big { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) })
	};
	let ifd = {
		let b = tiff.get(4..8)?;
		let raw = [b[0], b[1], b[2], b[3]];
		usize::try_from(if big { u32::from_be_bytes(raw) } else { u32::from_le_bytes(raw) }).ok()?
	};

	let entries = u16_at(ifd)?;
	(0..usize::from(entries)).find_map(|n| {
		let entry = ifd.checked_add(2)?.checked_add(n.checked_mul(12)?)?;
		(u16_at(entry)? == 0x0112 && u16_at(entry.checked_add(2)?)? == 3)
			.then(|| u16_at(entry.checked_add(8)?))
			.flatten()
			.filter(|o| (2..=8).contains(o))
	})
}

/// An APP1 segment holding nothing but the orientation.
fn orientation_only(orientation: u16) -> Vec<u8> {
	let mut payload = b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
	payload.extend_from_slice(&orientation.to_be_bytes());
	payload.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
	let len = u16::try_from(payload.len().saturating_add(2)).unwrap_or(u16::MAX);
	let mut segment = vec![0xFF, 0xE1];
	segment.extend_from_slice(&len.to_be_bytes());
	segment.extend_from_slice(&payload);
	segment
}

/// PNG: drops eXIf and the text chunks (tEXt, zTXt, iTXt), which hold EXIF,
/// XMP, comments and the software that made it; tIME, when it was last
/// edited; caBX, a C2PA record of the device and edits; and iCCP, a colour
/// profile that can name the camera or phone (colours then show as plain
/// sRGB). Every chunk is checked to be complete before anything is dropped.
fn png(file: &[u8]) -> Option<Vec<u8>> {
	let mut out = Vec::with_capacity(file.len());
	out.extend_from_slice(&file[..8]);
	let mut pos: usize = 8;
	let mut dropped = false;

	while pos < file.len() {
		let header = file.get(pos..pos.checked_add(8)?)?;
		let len = usize::try_from(u32::from_be_bytes([header[0], header[1], header[2], header[3]])).ok()?;
		let kind = &header[4..8];
		// Length, type, data, CRC.
		let end = pos.checked_add(12)?.checked_add(len)?;
		let chunk = file.get(pos..end)?;

		if matches!(kind, b"eXIf" | b"tEXt" | b"zTXt" | b"iTXt" | b"tIME" | b"caBX" | b"iCCP") {
			dropped = true;
		} else {
			out.extend_from_slice(chunk);
		}

		pos = end;
		if kind == b"IEND" {
			break;
		}
	}

	dropped.then_some(out)
}

/// WebP: drops the EXIF and XMP chunks and clears their flags in VP8X.
fn webp(file: &[u8]) -> Option<Vec<u8>> {
	let riff_len = usize::try_from(u32::from_le_bytes(file.get(4..8)?.try_into().ok()?)).ok()?;
	let body_end = riff_len.checked_add(8)?;
	if body_end > file.len() {
		return None;
	}

	let mut out = Vec::with_capacity(file.len());
	out.extend_from_slice(&file[..12]);
	let mut pos: usize = 12;
	let mut dropped = false;

	while pos < body_end {
		let header = file.get(pos..pos.checked_add(8)?)?;
		let kind = &header[..4];
		let len = usize::try_from(u32::from_le_bytes(header[4..8].try_into().ok()?)).ok()?;
		// Chunks are padded to an even length.
		let padded = len.checked_add(len & 1)?;
		let end = pos.checked_add(8)?.checked_add(padded)?;
		let chunk = file.get(pos..end.min(body_end))?;

		if matches!(kind, b"EXIF" | b"XMP ") {
			dropped = true;
		} else {
			out.extend_from_slice(chunk);
		}

		pos = end;
	}

	if !dropped {
		return None;
	}

	// VP8X flags: bit 3 EXIF, bit 2 XMP.
	if out.get(12..16) == Some(b"VP8X") {
		if let Some(flags) = out.get_mut(20) {
			*flags &= !0b0000_1100;
		}
	}

	let new_len = u32::try_from(out.len().checked_sub(8)?).ok()?;
	out[4..8].copy_from_slice(&new_len.to_le_bytes());

	Some(out)
}

/// Camera, phone and app file names: `PXL_20231105_123456789.jpg`,
/// `IMG_4021.HEIC`, `Screenshot_2023-11-05-12-34-56.png`, `WhatsApp Image
/// 2023-11-05 at 12.34.56.jpeg`, or any name with a date and time in it.
static CAMERA_NAME: LazyLock<Regex> = LazyLock::new(|| {
	Regex::new(
		r"(?ix)
		^(pxl|img|vid|mvimg|pano|burst|dscn?|dscf|dji|gopr|g[hx]\d\d|mvi|sam|kimg|lrm|pict?
		  |screenshot|screen[\s_-]?(recording|shot)|signal|whatsapp[\s_-](image|video|audio)
		  |photo|video|received|snapchat|fb_img)[\s_-]?.*\d{3,}
		|(19|20)\d\d[-_.]?[01]\d[-_.]?[0-3]\d[\s_T-]*[0-2]\d[-_.:]?[0-5]\d",
	)
	.expect("valid regex")
});

/// A neutral name for a file whose name came from a camera, phone or app,
/// which can tell when it was taken and with what: `image.jpg`, `video.mp4`,
/// keeping its extension. `None` keeps the name as it is.
#[must_use]
pub fn neutral_name(name: &str, content_type: Option<&str>) -> Option<String> {
	let (stem, ext) = match name.rsplit_once('.') {
		| Some((stem, ext))
			if !stem.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()) =>
			(stem, Some(ext.to_ascii_lowercase())),
		| _ => (name, None),
	};
	if !CAMERA_NAME.is_match(stem.trim()) {
		return None;
	}

	let kind = match content_type.and_then(|t| t.split('/').next()) {
		| Some("image") => "image",
		| Some("video") => "video",
		| Some("audio") => "audio",
		| _ => "file",
	};

	Some(match ext {
		| Some(ext) => format!("{kind}.{ext}"),
		| None => kind.to_owned(),
	})
}

#[cfg(test)]
mod tests {
	use super::{neutral_name, strip_metadata};

	fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
		let len = u16::try_from(payload.len() + 2).unwrap();
		let mut s = vec![0xFF, marker];
		s.extend_from_slice(&len.to_be_bytes());
		s.extend_from_slice(payload);
		s
	}

	#[test]
	fn jpeg_loses_exif_and_comments_keeps_the_rest() {
		let jfif = jpeg_segment(0xE0, b"JFIF\0\x01\x01");
		let icc = jpeg_segment(0xE2, b"ICC_PROFILE\0data");
		let scan = [0xFF, 0xDA, 0x00, 0x02, 1, 2, 3, 0xFF, 0xD9];
		let mut file = vec![0xFF, 0xD8];
		file.extend(&jfif);
		file.extend(jpeg_segment(0xE1, b"Exif\0\0GPS 51.5N 0.1W"));
		file.extend(&icc);
		file.extend(jpeg_segment(0xFE, b"taken at home"));
		file.extend_from_slice(&scan);

		let mut expected = vec![0xFF, 0xD8];
		expected.extend(&jfif);
		expected.extend(&icc);
		expected.extend_from_slice(&scan);

		assert_eq!(strip_metadata(&file), Some(expected));
	}

	#[test]
	fn jpeg_keeps_orientation_and_drops_extra_pictures() {
		// Big-endian EXIF: orientation 6 and a GPS IFD pointer.
		let exif = b"Exif\0\0MM\0*\0\0\0\x08\0\x02\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\x88\x25\0\x04\0\0\0\x01\0\0\0\x40\0\0\0\0";
		let scan = [0xFF, 0xDA, 0x00, 0x02, 1, 0xFF, 0x00, 2, 0xFF, 0xD0, 3];
		let mut file = vec![0xFF, 0xD8];
		file.extend(jpeg_segment(0xE1, exif));
		file.extend(jpeg_segment(0xE2, b"MPF\0\0\0"));
		file.extend(jpeg_segment(0xE6, b"GoPro GPMF track"));
		file.extend_from_slice(&scan);
		// A second scan, as progressive JPEGs have, then the end.
		file.extend(jpeg_segment(0xC4, b"\x10table"));
		file.extend_from_slice(&scan);
		file.extend_from_slice(&[0xFF, 0xD9]);
		// A second picture with its own EXIF, as phones append.
		file.extend_from_slice(&[0xFF, 0xD8]);
		file.extend(jpeg_segment(0xE1, b"Exif\0\0GPS"));
		file.extend_from_slice(&[0xFF, 0xD9]);

		let out = strip_metadata(&file).unwrap();
		let mut expected = vec![0xFF, 0xD8];
		expected.extend(super::orientation_only(6));
		expected.extend_from_slice(&scan);
		expected.extend(jpeg_segment(0xC4, b"\x10table"));
		expected.extend_from_slice(&scan);
		expected.extend_from_slice(&[0xFF, 0xD9]);
		assert_eq!(out, expected);
		assert_eq!(super::exif_orientation(&super::orientation_only(6)[4..]), Some(6));
	}

	#[test]
	fn clean_or_broken_files_are_left_alone() {
		let mut clean = vec![0xFF, 0xD8];
		clean.extend(jpeg_segment(0xE0, b"JFIF\0"));
		clean.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x02, 9, 0xFF, 0xD9]);
		assert_eq!(strip_metadata(&clean), None);

		let truncated = [0xFF, 0xD8, 0xFF, 0xE1, 0x00, 0x40, b'E'];
		assert_eq!(strip_metadata(&truncated), None);

		assert_eq!(strip_metadata(b"not an image at all"), None);
		assert_eq!(strip_metadata(&[]), None);
	}

	fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
		let mut c = u32::try_from(data.len()).unwrap().to_be_bytes().to_vec();
		c.extend_from_slice(kind);
		c.extend_from_slice(data);
		c.extend_from_slice(&[0, 0, 0, 0]);
		c
	}

	#[test]
	fn camera_names_become_neutral() {
		let n = |name, kind| neutral_name(name, Some(kind));
		assert_eq!(n("PXL_20231105_123456789.jpg", "image/jpeg").as_deref(), Some("image.jpg"));
		assert_eq!(n("IMG_4021.HEIC", "image/heic").as_deref(), Some("image.heic"));
		assert_eq!(n("VID_20231105_123456.mp4", "video/mp4").as_deref(), Some("video.mp4"));
		assert_eq!(
			n("WhatsApp Image 2023-11-05 at 12.34.56.jpeg", "image/jpeg").as_deref(),
			Some("image.jpeg")
		);
		assert_eq!(n("Screenshot_2023-11-05-12-34-56.png", "image/png").as_deref(), Some("image.png"));
		assert_eq!(n("holiday 2023-11-05 1234.jpg", "image/jpeg").as_deref(), Some("image.jpg"));
		assert_eq!(n("report.pdf", "application/pdf"), None);
		assert_eq!(n("cat.png", "image/png"), None);
		assert_eq!(n("chunk_0.enc", "application/octet-stream"), None);
		assert_eq!(n("image", "image/png"), None);
	}

	#[test]
	fn png_loses_exif_and_text() {
		let sig = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
		let ihdr = png_chunk(b"IHDR", &[0; 13]);
		let idat = png_chunk(b"IDAT", &[1, 2, 3]);
		let iend = png_chunk(b"IEND", &[]);
		let mut file = sig.to_vec();
		file.extend(&ihdr);
		file.extend(png_chunk(b"eXIf", b"MM\0*GPS"));
		file.extend(png_chunk(b"tEXt", b"Author\0me"));
		file.extend(png_chunk(b"iCCP", b"Pixel 8 Pro\0\0data"));
		file.extend(png_chunk(b"tIME", &[7, 234, 11, 5, 12, 0, 0]));
		file.extend(png_chunk(b"caBX", b"c2pa manifest"));
		file.extend(&idat);
		file.extend(&iend);

		let mut expected = sig.to_vec();
		expected.extend(&ihdr);
		expected.extend(&idat);
		expected.extend(&iend);

		assert_eq!(strip_metadata(&file), Some(expected));
	}

	fn webp_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
		let mut c = kind.to_vec();
		c.extend_from_slice(&u32::try_from(data.len()).unwrap().to_le_bytes());
		c.extend_from_slice(data);
		if data.len() % 2 == 1 {
			c.push(0);
		}
		c
	}

	fn riff(chunks: &[Vec<u8>]) -> Vec<u8> {
		let body: Vec<u8> = chunks.concat();
		let mut f = b"RIFF".to_vec();
		f.extend_from_slice(&u32::try_from(body.len() + 4).unwrap().to_le_bytes());
		f.extend_from_slice(b"WEBP");
		f.extend(body);
		f
	}

	#[test]
	fn webp_loses_exif_and_xmp_and_their_flags() {
		let mut vp8x = vec![0b0000_1100, 0, 0, 0];
		vp8x.extend_from_slice(&[0; 6]);
		let image = webp_chunk(b"VP8 ", &[1, 2, 3]);
		let file = riff(&[
			webp_chunk(b"VP8X", &vp8x),
			image.clone(),
			webp_chunk(b"EXIF", b"GPS"),
			webp_chunk(b"XMP ", b"<x/>"),
		]);

		let mut clean_vp8x = vp8x.clone();
		clean_vp8x[0] = 0;
		let expected = riff(&[webp_chunk(b"VP8X", &clean_vp8x), image]);

		assert_eq!(strip_metadata(&file), Some(expected));
	}
}
