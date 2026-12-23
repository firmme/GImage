use std::fs::File;
use std::io::BufReader;
use std::path::Path;

/// Parsed EXIF metadata summary for inspector display.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExifDetails {
    pub dpi: Option<(f64, f64)>,
    pub summary: String,
}

/// Read EXIF resolution and camera summary from an image container without decoding pixels.
pub fn read_exif(path: &Path) -> Option<ExifDetails> {
    let file = File::open(path).ok()?;
    let data = exif::Reader::new()
        .read_from_container(&mut BufReader::new(file))
        .ok()?;
    Some(ExifDetails {
        dpi: exif_dpi(&data),
        summary: exif_text(&data),
    })
}

fn exif_dpi(data: &exif::Exif) -> Option<(f64, f64)> {
    use exif::{In, Tag, Value};
    let unit = data
        .get_field(Tag::ResolutionUnit, In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .unwrap_or(2);
    let scale = match unit {
        2 => 1.0,
        3 => 2.54,
        _ => return None,
    };
    let axis = |tag| {
        let Value::Rational(values) = &data.get_field(tag, In::PRIMARY)?.value else {
            return None;
        };
        let dpi = values.first()?.to_f64() * scale;
        (dpi.is_finite() && dpi > 0.0).then_some(dpi)
    };
    Some((axis(Tag::XResolution)?, axis(Tag::YResolution)?))
}

fn exif_text(data: &exif::Exif) -> String {
    use exif::{In, Tag, Value};
    let get = |tag| data.get_field(tag, In::PRIMARY);
    let text = |tag| {
        let Value::Ascii(values) = &get(tag)?.value else {
            return None;
        };
        let value = String::from_utf8_lossy(values.first()?)
            .trim_matches(|ch: char| ch == '\0' || ch.is_whitespace())
            .to_owned();
        (!value.is_empty()).then_some(value)
    };
    let number = |tag| {
        let value = match &get(tag)?.value {
            Value::Rational(values) => values.first()?.to_f64(),
            Value::SRational(values) => values.first()?.to_f64(),
            other => f64::from(other.get_uint(0)?),
        };
        value.is_finite().then_some(value)
    };
    let display = |value: f64| {
        format!("{value:.2}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    };
    let choice = |tag, values: &[&str]| {
        let index = get(tag)?.value.get_uint(0)? as usize;
        values
            .get(index)
            .filter(|value| !value.is_empty())
            .map(|value| (*value).to_string())
    };
    let timestamp = text(Tag::DateTimeOriginal)
        .or_else(|| text(Tag::DateTimeDigitized))
        .or_else(|| text(Tag::DateTime))
        .map(|date| date.replacen(':', "-", 2));
    let shutter = number(Tag::ExposureTime)
        .filter(|seconds| *seconds > 0.0)
        .map(|seconds| {
            if seconds < 1.0 {
                format!("1/{} 秒", display(1.0 / seconds))
            } else {
                format!("{} 秒", display(seconds))
            }
        });
    let rows = [
        ("厂商", text(Tag::Make)),
        ("相机", text(Tag::Model)),
        ("镜头", text(Tag::LensModel)),
        ("拍摄时间", timestamp),
        ("快门速度", shutter),
        ("光圈", number(Tag::FNumber).map(|f| format!("f/{}", display(f)))),
        (
            "感光度",
            number(Tag::PhotographicSensitivity).map(|iso| format!("ISO {iso:.0}")),
        ),
        (
            "焦距",
            number(Tag::FocalLength).map(|mm| format!("{} mm", display(mm))),
        ),
        (
            "35 mm 等效焦距",
            number(Tag::FocalLengthIn35mmFilm)
                .filter(|mm| *mm > 0.0)
                .map(|mm| format!("{mm:.0} mm")),
        ),
        (
            "曝光补偿",
            number(Tag::ExposureBiasValue).map(|ev| format!("{ev:+.2} EV")),
        ),
        (
            "曝光模式",
            choice(Tag::ExposureMode, &["自动曝光", "手动曝光", "自动包围曝光"]),
        ),
        ("白平衡", choice(Tag::WhiteBalance, &["自动", "手动"])),
        (
            "闪光灯",
            get(Tag::Flash)
                .and_then(|field| field.value.get_uint(0))
                .map(|value| if value & 1 == 0 { "未闪光" } else { "已闪光" }.into()),
        ),
        (
            "方向",
            choice(
                Tag::Orientation,
                &[
                    "",
                    "正常",
                    "水平翻转",
                    "旋转 180°",
                    "垂直翻转",
                    "转置",
                    "顺时针旋转 90°",
                    "反转置",
                    "逆时针旋转 90°",
                ],
            ),
        ),
        (
            "色彩空间",
            get(Tag::ColorSpace).and_then(|field| match field.value.get_uint(0)? {
                1 => Some("sRGB".into()),
                2 => Some("Adobe RGB".into()),
                _ => None,
            }),
        ),
        ("软件", text(Tag::Software)),
    ];
    rows.into_iter()
        .filter_map(|(label, value)| value.map(|value| format!("{label}  {value}")))
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exif_turns_camera_values_into_readable_units() {
        use exif::{Field, In, Tag, Value, experimental::Writer};
        let fields = [
            Field {
                tag: Tag::ExposureTime,
                ifd_num: In::PRIMARY,
                value: Value::Rational(vec![(1, 125).into()]),
            },
            Field {
                tag: Tag::FNumber,
                ifd_num: In::PRIMARY,
                value: Value::Rational(vec![(28, 10).into()]),
            },
            Field {
                tag: Tag::Orientation,
                ifd_num: In::PRIMARY,
                value: Value::Short(vec![6]),
            },
            Field {
                tag: Tag::DateTimeOriginal,
                ifd_num: In::PRIMARY,
                value: Value::Ascii(vec![b"2026:12:04 11:20:30".to_vec()]),
            },
        ];
        let mut writer = Writer::new();
        for field in &fields {
            writer.push_field(field);
        }
        let mut bytes = std::io::Cursor::new(Vec::new());
        writer.write(&mut bytes, true).unwrap();
        let parsed = exif::Reader::new().read_raw(bytes.into_inner()).unwrap();
        let readable = exif_text(&parsed);
        for expected in ["1/125 秒", "f/2.8", "顺时针旋转 90°", "2026-12-04 11:20:30"] {
            assert!(readable.contains(expected), "{readable}");
        }
    }
}
