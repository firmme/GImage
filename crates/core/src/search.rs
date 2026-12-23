use crate::ImageFormat;
use std::ops::Range;

pub const TEXT_FIELDS: [(&str, &str); 6] = [
    ("name", "文件名"),
    ("folder", "文件夹名"),
    ("path", "路径"),
    ("ext", "扩展名"),
    ("tag", "标签"),
    ("note", "备注"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operator {
    Equal,
    Greater,
    AtLeast,
    Less,
    AtMost,
}

impl Operator {
    pub fn sql(self) -> &'static str {
        match self {
            Self::Equal => "=",
            Self::Greater => ">",
            Self::AtLeast => ">=",
            Self::Less => "<",
            Self::AtMost => "<=",
        }
    }

    fn split(input: &str) -> (Self, &str) {
        [
            (">=", Self::AtLeast),
            ("<=", Self::AtMost),
            (">", Self::Greater),
            ("<", Self::Less),
            ("=", Self::Equal),
        ]
        .into_iter()
        .find_map(|(prefix, op)| Some((op, input.strip_prefix(prefix)?)))
        .unwrap_or((Self::Equal, input))
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Condition {
    Fields(Vec<String>),
    Format(Vec<ImageFormat>),
    Dimensions(Vec<(u32, u32)>),
    Size(Operator, i64),
    Date(Operator, String),
    Duration(Operator, i64),
    Rating(Operator, Vec<i64>),
    Favorite(bool),
}

#[derive(Default)]
pub struct SearchQuery {
    pub keywords: Vec<String>,
    pub conditions: Vec<(Range<usize>, Condition)>,
}

impl SearchQuery {
    pub fn is_active(&self) -> bool {
        !self.keywords.is_empty()
            || self
                .conditions
                .iter()
                .any(|(_, item)| !matches!(item, Condition::Fields(_)))
    }

    pub fn parse(text: &str) -> Self {
        let mut result = Self::default();
        let mut start = None;
        let mut quoted = false;
        for (index, ch) in text
            .char_indices()
            .chain(std::iter::once((text.len(), ' ')))
        {
            if ch == '"' {
                quoted = !quoted;
            }
            if index == text.len() || (ch.is_whitespace() && !quoted) {
                if let Some(begin) = start.take() {
                    let token = &text[begin..index];
                    if let Some(condition) = (!quoted).then(|| parse_condition(token)).flatten() {
                        result.conditions.push((begin..index, condition));
                    } else {
                        let keyword = token
                            .strip_prefix('"')
                            .and_then(|value| value.strip_suffix('"'))
                            .unwrap_or(token);
                        if !keyword.is_empty() {
                            result.keywords.push(keyword.to_owned());
                        }
                    }
                }
            } else {
                start.get_or_insert(index);
            }
        }
        result
    }

    pub fn has_field(&self, field: &str, all_by_default: bool) -> bool {
        self.conditions
            .iter()
            .rev()
            .find_map(|(_, condition)| match condition {
                Condition::Fields(fields) => Some(fields.iter().any(|item| item == field)),
                _ => None,
            })
            .unwrap_or(all_by_default || field == "name")
    }
}

fn parse_condition(token: &str) -> Option<Condition> {
    let (key, value) = token.split_once(':')?;
    let value = value.to_ascii_lowercase();
    let (op, operand) = Operator::split(&value);
    Some(match key.to_ascii_lowercase().as_str() {
        "in" => {
            let fields = value.split(',').map(str::to_owned).collect::<Vec<_>>();
            if fields
                .iter()
                .any(|field| !TEXT_FIELDS.iter().any(|(key, _)| field == key))
            {
                return None;
            }
            Condition::Fields(fields)
        }
        "format" => Condition::Format(
            value
                .split(',')
                .map(|format| ImageFormat::from_catalog_extension(format.trim_start_matches('.')))
                .collect::<Option<_>>()?,
        ),
        "dimensions" => Condition::Dimensions(
            value
                .split(',')
                .map(|value| {
                    let (width, height) = value.split_once(['x', '×', '*'])?;
                    let (width, height) = (width.parse().ok()?, height.parse().ok()?);
                    (width > 0 && height > 0).then_some((width, height))
                })
                .collect::<Option<_>>()?,
        ),
        "size" => Condition::Size(
            op,
            measure(
                operand,
                &[
                    ("gb", 1024.0 * 1024.0 * 1024.0),
                    ("mb", 1024.0 * 1024.0),
                    ("kb", 1024.0),
                    ("b", 1.0),
                ],
                1.0,
            )?,
        ),
        "date" if valid_date(operand) => Condition::Date(op, operand.to_owned()),
        "duration" => Condition::Duration(
            op,
            measure(
                operand,
                &[
                    ("ms", 1.0),
                    ("s", 1000.0),
                    ("m", 60_000.0),
                    ("h", 3_600_000.0),
                ],
                1000.0,
            )?,
        ),
        "rating" => {
            let ratings: Vec<_> = operand
                .split(',')
                .map(|value| {
                    value
                        .parse::<i64>()
                        .ok()
                        .filter(|rating| (0..=5).contains(rating))
                })
                .collect::<Option<_>>()?;
            if op != Operator::Equal && ratings.len() != 1 {
                return None;
            }
            Condition::Rating(op, ratings)
        }
        "favorite" => Condition::Favorite(match value.as_str() {
            "yes" | "true" | "1" => true,
            "no" | "false" | "0" => false,
            _ => return None,
        }),
        _ => return None,
    })
}

fn measure(input: &str, units: &[(&str, f64)], default: f64) -> Option<i64> {
    let (number, factor) = units
        .iter()
        .find_map(|(unit, factor)| Some((input.strip_suffix(unit)?, *factor)))
        .unwrap_or((input, default));
    let value = number.parse::<f64>().ok()? * factor;
    (value.is_finite() && value >= 0.0 && value < i64::MAX as f64).then(|| value.round() as i64)
}

fn valid_date(input: &str) -> bool {
    let Some((year, rest)) = input.split_once('-') else {
        return false;
    };
    let Some((month, day)) = rest.split_once('-') else {
        return false;
    };
    if year.len() != 4
        || month.len() != 2
        || day.len() != 2
        || !year
            .bytes()
            .chain(month.bytes())
            .chain(day.bytes())
            .all(|byte| byte.is_ascii_digit())
    {
        return false;
    }
    let year: u32 = year.parse().unwrap_or(0);
    let leap = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let max = match month {
        "02" => 28 + u32::from(leap),
        "04" | "06" | "09" | "11" => 30,
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => 31,
        _ => return false,
    };
    year > 0 && (1..=max).contains(&day.parse().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_structured_conditions_and_quoted_keywords() {
        let query = SearchQuery::parse(
            r#"in:name,tag "sunset beach" format:jpg,png size:>=2.5mb date:2024-02-29 rating:4,5 favorite:yes duration:<90s"#,
        );
        assert!(query.is_active());
        assert_eq!(query.keywords, vec!["sunset beach"]);
        assert!(query.has_field("name", false));
        assert!(query.has_field("tag", false));
        assert!(!query.has_field("note", true));
        assert_eq!(query.conditions.len(), 7);
        assert!(matches!(
            &query.conditions[1].1,
            Condition::Format(formats) if formats == &[ImageFormat::Jpeg, ImageFormat::Png]
        ));
        assert!(matches!(
            &query.conditions[2].1,
            Condition::Size(Operator::AtLeast, bytes) if *bytes == (2.5 * 1024.0 * 1024.0) as i64
        ));
        assert!(matches!(
            &query.conditions[3].1,
            Condition::Date(Operator::Equal, date) if date == "2024-02-29"
        ));
        assert!(matches!(
            &query.conditions[4].1,
            Condition::Rating(Operator::Equal, ratings) if ratings == &[4, 5]
        ));
        assert!(matches!(&query.conditions[5].1, Condition::Favorite(true)));
        assert!(matches!(
            &query.conditions[6].1,
            Condition::Duration(Operator::Less, 90_000)
        ));
    }

    #[test]
    fn rejects_invalid_dates_and_falls_back_to_keywords() {
        let query = SearchQuery::parse("date:2023-02-29 rating:>3,4 in:unknown");
        assert!(query.conditions.is_empty());
        assert_eq!(query.keywords, vec!["date:2023-02-29", "rating:>3,4", "in:unknown"]);

        let scope_only = SearchQuery::parse("in:name");
        assert!(!scope_only.is_active());
    }
}
