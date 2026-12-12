//! 배치 결과를 PDF로 쓴다. 글꼴은 쓴 글자만 남겨(subset) CID 글꼴로 넣고, ToUnicode를 달아 PDF에서도 글자를 복사할 수 있게 한다.

use crate::fonts::{DocFont, Fonts};
use crate::layout::{Item, Layout};
use crate::model::Document;
use anyhow::{Context, Result};
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Object, ObjectId, Stream, StringFormat};
use std::collections::{BTreeMap, HashMap};
use subsetter::GlyphRemapper;

struct FontUse<'a> {
    font: &'a DocFont,
    remap: GlyphRemapper,
    /// 새 글리프 번호 → 글자
    unicode: BTreeMap<u16, String>,
}

impl FontUse<'_> {
    fn encode(&mut self, text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len() * 2);
        for c in text.chars() {
            let old = self.font.glyph(c).map(|g| g.0).unwrap_or(0);
            let new = self.remap.remap(old);
            if old != 0 {
                self.unicode.entry(new).or_insert_with(|| c.to_string());
            }
            out.extend_from_slice(&new.to_be_bytes());
        }
        out
    }
}

pub fn write_pdf(doc: &Document, layout: &Layout, fonts: &Fonts, title: &str) -> Result<Vec<u8>> {
    let mut pdf = lopdf::Document::with_version("1.7");
    let pages_id = pdf.new_object_id();
    let mut uses = [
        FontUse { font: &fonts.regular, remap: GlyphRemapper::new(), unicode: BTreeMap::new() },
        FontUse { font: &fonts.bold, remap: GlyphRemapper::new(), unicode: BTreeMap::new() },
    ];
    let same_file = std::ptr::eq(fonts.regular.data.as_ptr(), fonts.bold.data.as_ptr());
    let font_ids = [pdf.new_object_id(), pdf.new_object_id()];
    let mut images: HashMap<usize, Option<(ObjectId, String)>> = HashMap::new();
    let h = layout.height;

    let mut page_ids = vec![];
    for page in &layout.pages {
        let mut ops: Vec<Operation> = vec![];
        let mut used_fonts = [false; 2];
        let mut xobjects = lopdf::Dictionary::new();
        for it in &page.items {
            match it {
                Item::Fill { x, y, w, h: rh, color } => {
                    ops.push(rgb("rg", *color));
                    ops.push(Operation::new("re", vec![(*x).into(), (h - y - rh).into(), (*w).into(), (*rh).into()]));
                    ops.push(Operation::new("f", vec![]));
                }
                Item::Line { x1, y1, x2, y2, width, color } => {
                    ops.push(rgb("RG", *color));
                    ops.push(Operation::new("w", vec![(*width).into()]));
                    ops.push(Operation::new("m", vec![(*x1).into(), (h - y1).into()]));
                    ops.push(Operation::new("l", vec![(*x2).into(), (h - y2).into()]));
                    ops.push(Operation::new("S", vec![]));
                }
                Item::Text { x, y, size, bold, italic, color, text } => {
                    let fi = if *bold && !same_file { 1 } else { 0 };
                    let synthetic = *bold && (same_file || fonts.bold.synthetic_bold);
                    used_fonts[fi] = true;
                    let bytes = uses[fi].encode(text);
                    ops.push(Operation::new("BT", vec![]));
                    ops.push(Operation::new("Tf", vec![Object::Name(format!("F{fi}").into_bytes()), (*size).into()]));
                    ops.push(rgb("rg", *color));
                    if synthetic {
                        ops.push(rgb("RG", *color));
                        ops.push(Operation::new("w", vec![(size * 0.035).into()]));
                        ops.push(Operation::new("Tr", vec![2.into()]));
                    } else {
                        ops.push(Operation::new("Tr", vec![0.into()]));
                    }
                    let skew = if *italic { 0.21 } else { 0.0 };
                    ops.push(Operation::new("Tm", vec![1.into(), 0.into(), skew.into(), 1.into(), (*x).into(), (h - y).into()]));
                    ops.push(Operation::new("Tj", vec![Object::String(bytes, StringFormat::Hexadecimal)]));
                    ops.push(Operation::new("ET", vec![]));
                }
                Item::Image { x, y, w, h: ih, index } => {
                    let entry = images.entry(*index).or_insert_with(|| {
                        let data = doc.images.get(*index)?;
                        let id = image_xobject(&mut pdf, &data.bytes).ok()?;
                        Some((id, format!("Im{index}")))
                    });
                    match entry {
                        Some((id, name)) => {
                            xobjects.set(name.as_bytes().to_vec(), *id);
                            ops.push(Operation::new("q", vec![]));
                            ops.push(Operation::new("cm", vec![(*w).into(), 0.into(), 0.into(), (*ih).into(), (*x).into(), (h - y - ih).into()]));
                            ops.push(Operation::new("Do", vec![Object::Name(name.as_bytes().to_vec())]));
                            ops.push(Operation::new("Q", vec![]));
                        }
                        None => {
                            // WMF 같은 못 읽는 그림 자리
                            ops.push(rgb("rg", [235, 235, 235]));
                            ops.push(rgb("RG", [170, 170, 170]));
                            ops.push(Operation::new("w", vec![0.5.into()]));
                            ops.push(Operation::new("re", vec![(*x).into(), (h - y - ih).into(), (*w).into(), (*ih).into()]));
                            ops.push(Operation::new("B", vec![]));
                        }
                    }
                }
            }
        }
        let content = Content { operations: ops };
        let mut stream = Stream::new(dictionary! {}, content.encode()?);
        let _ = stream.compress();
        let content_id = pdf.add_object(stream);
        let mut font_dict = lopdf::Dictionary::new();
        for (i, used) in used_fonts.iter().enumerate() {
            if *used {
                font_dict.set(format!("F{i}"), font_ids[i]);
            }
        }
        let resources = dictionary! { "Font" => font_dict, "XObject" => xobjects };
        let page_id = pdf.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), layout.width.into(), layout.height.into()],
            "Contents" => content_id,
            "Resources" => resources,
        });
        page_ids.push(page_id);
    }

    for (i, u) in uses.iter().enumerate() {
        if u.unicode.is_empty() && u.remap.num_gids() <= 1 {
            // 쓰이지 않은 글꼴도 참조 번호는 이미 잡혀 있으니 빈 사전으로 채운다
            pdf.objects.insert(font_ids[i], Object::Dictionary(dictionary! {}));
            continue;
        }
        let obj = embed_font(&mut pdf, u, i)?;
        pdf.objects.insert(font_ids[i], obj);
    }

    let count = page_ids.len() as i64;
    pdf.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => page_ids.into_iter().map(Object::Reference).collect::<Vec<_>>(), "Count" => count }));
    let catalog = pdf.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    pdf.trailer.set("Root", catalog);
    let info = pdf.add_object(dictionary! {
        "Title" => Object::String(utf16be(title), StringFormat::Hexadecimal),
        "Producer" => Object::string_literal("LiteSuite HWP"),
    });
    pdf.trailer.set("Info", info);
    let mut buf = vec![];
    pdf.save_to(&mut buf)?;
    Ok(buf)
}

fn rgb(op: &str, c: [u8; 3]) -> Operation {
    Operation::new(op, c.iter().map(|v| Object::Real(*v as f64 / 255.0)).collect())
}

fn utf16be(s: &str) -> Vec<u8> {
    let mut v = vec![0xFE, 0xFF];
    for u in s.encode_utf16() {
        v.extend_from_slice(&u.to_be_bytes());
    }
    v
}

fn embed_font(pdf: &mut lopdf::Document, u: &FontUse, n: usize) -> Result<Object> {
    let f = u.font;
    let data = subsetter::subset(f.data, f.index, &u.remap).map_err(|e| anyhow::anyhow!("글꼴을 줄이지 못했습니다: {e}"))?;
    let tag: String = (0..6).map(|i| (b'A' + ((n * 7 + i * 3 + data.len()) % 26) as u8) as char).collect();
    let base = format!("{tag}+{}", f.name.replace(' ', ""));

    let mut file = if f.cff {
        Stream::new(dictionary! { "Subtype" => "OpenType" }, data)
    } else {
        let len = data.len() as i64;
        Stream::new(dictionary! { "Length1" => len }, data)
    };
    let _ = file.compress();
    let file_id = pdf.add_object(file);

    let upem = f.face.units_per_em() as f32;
    let s = |v: i16| (v as f32 * 1000.0 / upem) as i64;
    let bb = f.face.global_bounding_box();
    let mut desc = dictionary! {
        "Type" => "FontDescriptor",
        "FontName" => Object::Name(base.clone().into_bytes()),
        "Flags" => 4,
        "FontBBox" => vec![s(bb.x_min).into(), s(bb.y_min).into(), s(bb.x_max).into(), s(bb.y_max).into()],
        "ItalicAngle" => 0,
        "Ascent" => s(f.face.ascender()),
        "Descent" => s(f.face.descender()),
        "CapHeight" => s(f.face.capital_height().unwrap_or(f.face.ascender())),
        "StemV" => 80,
    };
    desc.set(if f.cff { "FontFile3" } else { "FontFile2" }, file_id);
    let desc_id = pdf.add_object(desc);

    // 새 글리프 번호 순서대로 원래 글리프 폭
    let widths: Vec<Object> = u.remap.remapped_gids().map(|old| Object::Integer(f.glyph_width_1000(ttf_parser::GlyphId(old)).round() as i64)).collect();
    let mut cid = dictionary! {
        "Type" => "Font",
        "Subtype" => if f.cff { "CIDFontType0" } else { "CIDFontType2" },
        "BaseFont" => Object::Name(base.clone().into_bytes()),
        "CIDSystemInfo" => dictionary! { "Registry" => Object::string_literal("Adobe"), "Ordering" => Object::string_literal("Identity"), "Supplement" => 0 },
        "FontDescriptor" => desc_id,
        "W" => vec![0.into(), Object::Array(widths)],
        "DW" => 1000,
    };
    if !f.cff {
        cid.set("CIDToGIDMap", "Identity");
    }
    let cid_id = pdf.add_object(cid);

    let mut cmap = String::from("/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<0000> <FFFF>\nendcodespacerange\n");
    let entries: Vec<_> = u.unicode.iter().collect();
    for chunk in entries.chunks(100) {
        cmap.push_str(&format!("{} beginbfchar\n", chunk.len()));
        for (g, s) in chunk {
            let hex: String = s.encode_utf16().map(|x| format!("{x:04X}")).collect();
            cmap.push_str(&format!("<{g:04X}> <{hex}>\n"));
        }
        cmap.push_str("endbfchar\n");
    }
    cmap.push_str("endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n");
    let mut cmap_stream = Stream::new(dictionary! {}, cmap.into_bytes());
    let _ = cmap_stream.compress();
    let cmap_id = pdf.add_object(cmap_stream);

    Ok(Object::Dictionary(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type0",
        "BaseFont" => Object::Name(base.into_bytes()),
        "Encoding" => "Identity-H",
        "DescendantFonts" => vec![Object::Reference(cid_id)],
        "ToUnicode" => cmap_id,
    }))
}

fn jpeg_components(bytes: &[u8]) -> Option<u8> {
    let mut i = 2;
    while i + 9 < bytes.len() {
        if bytes[i] != 0xFF {
            return None;
        }
        let marker = bytes[i + 1];
        let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            return bytes.get(i + 9).copied();
        }
        i += 2 + len;
    }
    None
}

fn image_xobject(pdf: &mut lopdf::Document, bytes: &[u8]) -> Result<ObjectId> {
    let img = image::load_from_memory(bytes).context("그림을 읽을 수 없습니다")?;
    let (w, h) = (img.width() as i64, img.height() as i64);
    if bytes.starts_with(&[0xFF, 0xD8]) {
        if let Some(n @ (1 | 3)) = jpeg_components(bytes) {
            let cs = if n == 1 { "DeviceGray" } else { "DeviceRGB" };
            let dict = dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => w, "Height" => h, "ColorSpace" => cs, "BitsPerComponent" => 8, "Filter" => "DCTDecode" };
            return Ok(pdf.add_object(Stream::new(dict, bytes.to_vec()).with_compression(false)));
        }
    }
    let rgba = img.to_rgba8();
    let mut dict = dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => w, "Height" => h, "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8 };
    let alpha: Vec<u8> = rgba.pixels().map(|p| p.0[3]).collect();
    if alpha.iter().any(|&a| a != 255) {
        let mut sm = Stream::new(dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => w, "Height" => h, "ColorSpace" => "DeviceGray", "BitsPerComponent" => 8 }, alpha);
        let _ = sm.compress();
        dict.set("SMask", pdf.add_object(sm));
    }
    let rgb = image::DynamicImage::ImageRgba8(rgba).to_rgb8().into_raw();
    let mut s = Stream::new(dict, rgb);
    let _ = s.compress();
    Ok(pdf.add_object(s))
}
