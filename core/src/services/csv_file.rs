//! Reading the files banks export: their text encoding, separators, dates and
//! amounts. Whatever can't be read for certain is reported, never guessed at,
//! because a wrong amount is worse than a missing one.

use std::borrow::Cow;
use std::path::Path;

use anyhow::{Context, Result};
use chrono::{Datelike, NaiveDate};
use rust_decimal::Decimal;

use super::import::NumberFormat;

/// A bank's file, split into columns.
pub struct CsvFile {
    pub headers: Vec<String>,
    pub rows: Vec<Row>,
    pub delimiter: u8,
}

pub struct Row {
    /// Line of the file it starts on, counted from 1
    pub line: u64,
    /// None when the columns don't line up with the headers
    pub fields: Option<csv::StringRecord>,
}

impl CsvFile {
    pub fn read(path: &Path, skip_rows: u32) -> Result<Self> {
        let bytes = std::fs::read(path).context("Failed to read CSV file")?;
        let text = decode(&bytes);

        let mut rest = text.as_ref();
        for _ in 0..skip_rows {
            rest = rest.split_once('\n').map_or("", |(_, after)| after);
        }
        let Some(header_line) = rest.lines().find(|l| !l.trim().is_empty()) else {
            anyhow::bail!("No header row found after skipping {} rows", skip_rows);
        };
        let delimiter = detect_delimiter(header_line);

        // Some banks leave the headers out.
        let first = split_line(header_line, delimiter);
        let has_headers = !is_data(&first);
        let mut reader = csv::ReaderBuilder::new()
            .delimiter(delimiter)
            .flexible(true)
            .has_headers(has_headers)
            .from_reader(rest.as_bytes());
        let headers: Vec<String> = if has_headers {
            reader
                .headers()
                .context("Failed to read the header row")?
                .iter()
                .map(|h| h.trim().trim_start_matches('#').to_string())
                .collect()
        } else {
            (1..=first.len()).map(|i| format!("Column {i}")).collect()
        };

        // A quote that's never closed swallows the rows after it.
        let open_quote = rest.matches('"').count() % 2 == 1;

        let mut rows = Vec::new();
        let (mut line, mut counted) = (1 + skip_rows as u64, 0);
        for record in reader.records() {
            let record = record.context("Failed to read CSV file")?;
            // The reader's own count is off after Windows line endings and
            // empty lines: to it, a row starts right where the last one ended.
            let mut start = record.position().map_or(0, |p| p.byte() as usize);
            while matches!(rest.as_bytes().get(start), Some(b'\r' | b'\n')) {
                start += 1;
            }
            let passed = &rest.as_bytes()[counted..start];
            line += passed.iter().filter(|&&b| b == b'\n').count() as u64;
            counted = start;
            // Many banks end every row with a separator. Anything else beyond
            // the last header means that the columns have shifted.
            let lined_up = record
                .iter()
                .skip(headers.len())
                .all(|f| f.trim().is_empty())
                && !(open_quote && record.iter().any(|f| f.contains('\n')));
            rows.push(Row {
                line,
                fields: lined_up.then_some(record),
            });
        }

        Ok(Self {
            headers,
            rows,
            delimiter,
        })
    }
}

impl CsvFile {
    /// How many lines there are above the headers, or above the first row if there are
    /// no headers. Some banks put a summary there.
    pub fn find_start(path: &Path) -> Result<u32> {
        const LINES: usize = 40;
        let bytes = std::fs::read(path).context("Failed to read CSV file")?;
        let text = decode(&bytes);
        let lines: Vec<(u32, Vec<String>)> = (0..)
            .zip(text.split('\n').take(LINES))
            .filter(|(_, line)| !line.trim().is_empty())
            .map(|(i, line)| (i, split_line(line, detect_delimiter(line))))
            .collect();

        let names_columns = |cells: &[String]| {
            let has = |patterns: &[&str]| find_header(cells, patterns, |_| true).cloned();
            let amount = has(&["amount", "amt", "total", "debit", "credit", "withdrawal"]);
            let date = has(&["date", "posted", "dt"]);
            date.is_some() && amount.is_some() && date != amount
        };
        let width = |cells: &[String]| {
            cells
                .iter()
                .rposition(|c| !c.is_empty())
                .map_or(0, |i| i + 1)
        };
        // Headers hold no values, and are above rows that fit under them. Not always right
        // above: the first ones can be pending, without a date.
        let is_above_rows = |at: usize| {
            let (headers, below) = (&lines[at].1, &lines[at + 1..]);
            let fits = |row: &[String]| is_data(row) && width(row) <= width(headers);
            let has_values = headers.iter().any(|h| is_date(h) || is_amount(h));
            width(headers) > 1 && !has_values && below.iter().any(|(_, row)| fits(row))
        };
        let candidates = || (0..lines.len()).filter(|&at| is_above_rows(at));
        // The widest table wins: a summary can be one too.
        let named = candidates()
            .filter(|&at| names_columns(&lines[at].1))
            .min_by_key(|&at| (std::cmp::Reverse(width(&lines[at].1)), at));
        let first_row = lines.iter().position(|(_, row)| is_data(row));
        let closest = || candidates().filter(|&at| Some(at) < first_row).next_back();
        let start = named.or_else(closest).or(first_row);
        Ok(start.map_or(0, |at| lines[at].0))
    }
}

fn split_line(line: &str, delimiter: u8) -> Vec<String> {
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .has_headers(false)
        .from_reader(line.as_bytes());
    let record = reader.records().next().and_then(|r| r.ok());
    let cells = record.iter().flatten().map(|c| c.trim().to_string());
    cells.collect()
}

/// Whether this is a row of a bank's file, and not its headers: a date and an amount
fn is_data(cells: &[String]) -> bool {
    cells.iter().any(|c| is_date(c)) && cells.iter().any(|c| !is_date(c) && is_amount(c))
}

fn is_amount(cell: &str) -> bool {
    [NumberFormat::Us, NumberFormat::Eu, NumberFormat::EuSpace]
        .iter()
        .any(|&f| parse_amount(cell, f).is_some())
}

/// UTF-8, or what older bank software writes instead.
fn decode(bytes: &[u8]) -> Cow<'_, str> {
    let (encoding, skip) = encoding_rs::Encoding::for_bom(bytes).unwrap_or_else(|| {
        if std::str::from_utf8(bytes).is_ok() {
            (encoding_rs::UTF_8, 0)
        } else {
            (encoding_rs::WINDOWS_1252, 0)
        }
    });
    encoding.decode_without_bom_handling(&bytes[skip..]).0
}

fn detect_delimiter(line: &str) -> u8 {
    let count = |c: char| line.matches(c).count();
    let (semicolons, commas, tabs) = (count(';'), count(','), count('\t'));
    if semicolons > commas && semicolons > tabs {
        b';'
    } else if tabs > commas && tabs > semicolons {
        b'\t'
    } else {
        b','
    }
}

/// How a file writes its dates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DateFormat(&'static str);

const DATE_FORMATS: &[&str] = &[
    "%Y-%m-%d",
    "%Y/%m/%d",
    "%Y.%m.%d",
    "%Y%m%d", // year first
    "%m/%d/%Y",
    "%d/%m/%Y",
    "%m-%d-%Y",
    "%d-%m-%Y",
    "%d.%m.%Y", //
    "%m/%d/%y",
    "%d/%m/%y",
    "%m-%d-%y",
    "%d-%m-%y",
    "%d.%m.%y", //
    "%d %b %Y",
    "%d-%b-%Y",
    "%b %d, %Y",
    "%b %d %Y",
    "%d %b %y",
    "%d-%b-%y",
];

impl DateFormat {
    /// The format that fits most of the dates. One format is used for the whole
    /// file, because 05/04 can only be understood by looking at the other rows.
    /// `day_first` decides when they don't settle it.
    pub fn detect<'a>(dates: impl Iterator<Item = &'a str> + Clone, day_first: bool) -> Self {
        let mut best = (0, DATE_FORMATS[0]);
        for &format in DATE_FORMATS {
            let fits = dates
                .clone()
                .filter(|d| DateFormat(format).parse(d).is_some())
                .count();
            let wins_tie = day_first && fits == best.0 && best.1.starts_with("%m");
            if fits > best.0 || (fits > 0 && wins_tie && format.starts_with("%d")) {
                best = (fits, format);
            }
        }
        Self(best.1)
    }

    pub fn parse(&self, s: &str) -> Option<NaiveDate> {
        let (date, rest) = NaiveDate::parse_and_remainder(s.trim(), self.0).ok()?;
        // A time may follow.
        let rest = rest.trim_start_matches(['T', ' ', ',']);
        let time_or_nothing = rest.is_empty() || rest.contains(':');
        (time_or_nothing && (1900..2200).contains(&date.year())).then_some(date)
    }
}

/// Whether this is a date and nothing else
pub fn is_date(s: &str) -> bool {
    DATE_FORMATS
        .iter()
        .any(|f| DateFormat(f).parse(s).is_some())
}

/// Read an amount. None if there isn't one, or if it isn't in this format.
pub fn parse_amount(s: &str, format: NumberFormat) -> Option<Amount> {
    let text: String = s
        .chars()
        .map(|c| match c {
            '\u{2212}' | '\u{2012}' | '\u{2013}' | '\u{FE63}' | '\u{FF0D}' => '-',
            '\u{00A0}' | '\u{2009}' | '\u{202F}' => ' ',
            '\u{2019}' => '\'',
            c => c,
        })
        .collect();

    let mut start = text.find(|c: char| c.is_ascii_digit())?;
    let end = text.rfind(|c: char| c.is_ascii_digit())? + 1;
    // ".50", but not the dot of "Rs.50"
    let before = text[..start].trim_end_matches(['.', ',']);
    if before.len() + 1 == start && !before.ends_with(char::is_alphabetic) {
        start -= 1;
    }
    let (prefix, number, suffix) = (&text[..start], &text[start..end], &text[end..]);

    let word = |s: &str| -> String { s.chars().filter(|c| c.is_alphabetic()).collect() };
    let words = [word(prefix), word(suffix)];
    // A currency fits in four letters. More than that is a description.
    if words.iter().any(|w| w.chars().count() > 4) {
        return None;
    }
    let marked = |mark: &str| words.iter().any(|w| w.eq_ignore_ascii_case(mark));

    let value = parse_number(number, format)?;
    let negative = [prefix, suffix].iter().any(|s| s.contains('-'))
        || (prefix.contains('(') && suffix.contains(')'));
    Some(if marked("DR") {
        Amount::Marked(-value)
    } else if marked("CR") {
        Amount::Marked(value)
    } else if negative {
        Amount::Plain(-value)
    } else {
        Amount::Plain(value)
    })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Amount {
    Plain(Decimal),
    /// The bank wrote DR or CR next to it, so its sign is certain.
    Marked(Decimal),
}

impl Amount {
    pub fn value(self) -> Decimal {
        match self {
            Amount::Plain(v) | Amount::Marked(v) => v,
        }
    }
}

/// `number` starts with a digit or a decimal separator, and ends with a digit.
fn parse_number(number: &str, format: NumberFormat) -> Option<Decimal> {
    let (group, decimal) = match format {
        NumberFormat::Us => (',', '.'),
        NumberFormat::Eu => ('.', ','),
        NumberFormat::EuSpace => (' ', ','),
    };
    // Some banks leave out the decimals of whole amounts, or use a point
    // whatever the country.
    let decimal = match format {
        NumberFormat::EuSpace if !number.contains(',') => '.',
        _ => decimal,
    };

    let (whole, fraction) = number.split_once(decimal).unwrap_or((number, ""));
    if !fraction.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    // "12,50" isn't 1250: a thousands separator has three digits after it.
    let groups: Vec<&str> = whole.split([group, ' ', '\'']).collect();
    let digits_only = groups.iter().all(|g| g.chars().all(|c| c.is_ascii_digit()));
    let grouped = groups.len() == 1
        || (groups.iter().all(|g| (1..=3).contains(&g.len())) && groups.last()?.len() == 3);
    if !digits_only || !grouped {
        return None;
    }

    let whole = groups.concat();
    let whole = if whole.is_empty() { "0" } else { &whole };
    if fraction.is_empty() {
        whole.parse().ok()
    } else {
        format!("{whole}.{fraction}").parse().ok()
    }
}

/// The header that fits best: the closest match, then the earliest pattern.
/// Short patterns have to be a word of their own: "description" contains "cr".
pub fn find_header<'a>(
    headers: &'a [String],
    patterns: &[&str],
    allowed: impl Fn(&str) -> bool,
) -> Option<&'a String> {
    let words = |s: &str| -> String {
        let spaced: String = s
            .to_lowercase()
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { ' ' })
            .collect();
        format!(
            " {} ",
            spaced.split_whitespace().collect::<Vec<_>>().join(" ")
        )
    };
    let fits: [fn(&str, &str) -> bool; 3] = [
        |h, p| h.trim() == p,
        |h, p| h.contains(&format!(" {p} ")),
        |h, p| p.len() > 2 && h.contains(p),
    ];
    let find = |fits: &fn(&str, &str) -> bool, pattern: &&str| {
        headers
            .iter()
            .find(|h| allowed(h) && fits(&words(h), pattern))
    };
    fits.iter()
        .find_map(|fits| patterns.iter().find_map(|p| find(fits, p)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use NumberFormat::*;

    fn amount(s: &str, format: NumberFormat) -> Option<String> {
        parse_amount(s, format).map(|a| a.value().to_string())
    }

    #[test]
    fn amounts() {
        for (text, format, expected) in [
            ("100.50", Us, Some("100.50")),
            ("  -50.25 ", Us, Some("-50.25")),
            ("+7", Us, Some("7")),
            (".50", Us, Some("0.50")),
            ("-$.50", Us, Some("-0.50")),
            ("1,234.56", Us, Some("1234.56")),
            ("1,23,456.00", Us, Some("123456.00")),
            ("$100.00", Us, Some("100.00")),
            ("-$50.00", Us, Some("-50.00")),
            ("$-50.00", Us, Some("-50.00")),
            ("(1,234.56)", Us, Some("-1234.56")),
            ("($5.00) USD", Us, Some("-5.00")),
            ("100.50 USD", Us, Some("100.50")),
            ("Rs.500.00", Us, Some("500.00")),
            ("1'234.50", Us, Some("1234.50")),
            ("\u{2212}5.00", Us, Some("-5.00")),
            ("5.00-", Us, Some("-5.00")),
            ("5.00 DR", Us, Some("-5.00")),
            ("5.00 cr", Us, Some("5.00")),
            ("1.234,56", Eu, Some("1234.56")),
            ("100,50 EUR", Eu, Some("100.50")),
            ("100,00 kr.", Eu, Some("100.00")),
            ("8 019,40 PLN", EuSpace, Some("8019.40")),
            ("8\u{A0}019,40 zł", EuSpace, Some("8019.40")),
            ("12.50", EuSpace, Some("12.50")),
            // Not amounts, or not in this format
            ("", Us, None),
            ("--", Us, None),
            ("abc", Us, None),
            ("PAYROLL 7208987070", Us, None),
            ("2026-04-01", Us, None),
            ("1.2E3", Us, None),
            ("3,50", Us, None),
            ("1.234,56", Us, None),
            ("12.50", Eu, None),
            ("1,234.56", Eu, None),
        ] {
            assert_eq!(
                amount(text, format).as_deref(),
                expected,
                "{text:?} {format}"
            );
        }
    }

    #[test]
    fn dates() {
        let read = |day_first, dates: &[&str]| -> Vec<String> {
            let format = DateFormat::detect(dates.iter().copied(), day_first);
            dates
                .iter()
                .map(|d| format.parse(d).map_or("-".into(), |d| d.to_string()))
                .collect()
        };
        assert_eq!(read(false, &["2026-04-05"]), ["2026-04-05"]);
        assert_eq!(read(false, &["04/05/2026"]), ["2026-04-05"]);
        assert_eq!(read(true, &["05/04/2026"]), ["2026-04-05"]);
        assert_eq!(read(false, &["4/5/26"]), ["2026-04-05"]);
        assert_eq!(read(false, &["05.04.2026"]), ["2026-04-05"]);
        assert_eq!(read(false, &["5 Apr 2026", "Apr 5, 2026"])[0], "2026-04-05");
        assert_eq!(read(false, &["2026-04-05T10:30:00Z"]), ["2026-04-05"]);
        assert_eq!(read(false, &["04/05/2026 10:30 AM"]), ["2026-04-05"]);
        assert_eq!(read(false, &["Total", ""]), ["-", "-"]);
        // The other rows settle what 05/04 means, whatever was expected.
        let april = ["2026-04-05", "2026-04-13"];
        assert_eq!(read(false, &["05/04/2026", "13/04/2026"]), april);
        assert_eq!(read(true, &["04/05/2026", "04/13/2026"]), april);
    }

    #[test]
    fn finds_headers() {
        let headers = |s: &str| -> Vec<String> { s.split(',').map(String::from).collect() };
        let find = |h: &str, p: &[&str]| find_header(&headers(h), p, |_| true).cloned();
        assert_eq!(find("Description,CR", &["cr"]).as_deref(), Some("CR"));
        assert_eq!(find("Description", &["cr"]), None);
        assert_eq!(
            find("Posting Date,Date", &["date"]).as_deref(),
            Some("Date")
        );
        assert_eq!(find("TxnDate", &["date"]).as_deref(), Some("TxnDate"));
        let chase = find("Details,Description", &["description", "details"]);
        assert_eq!(chase.as_deref(), Some("Description"));
    }

    fn written(value: Decimal, format: NumberFormat, style: usize) -> String {
        let text = format!("{:.2}", value.abs());
        let (whole, cents) = text.split_once('.').unwrap();
        let (group, decimal) = match format {
            Us => (",", "."),
            Eu => (".", ","),
            EuSpace => ("\u{202F}", ","),
        };
        let mut grouped = String::new();
        for (i, c) in whole.chars().enumerate() {
            if i > 0 && (whole.len() - i) % 3 == 0 && style % 2 == 0 {
                grouped.push_str(group);
            }
            grouped.push(c);
        }
        let number = format!("{grouped}{decimal}{cents}");
        if value.is_sign_positive() || value.is_zero() {
            return [
                number.clone(),
                format!("{number} EUR"),
                format!("€{number} CR"),
            ][style / 2 % 3]
                .clone();
        }
        match style / 2 % 5 {
            0 => format!("-{number}"),
            1 => format!("({number})"),
            2 => format!("\u{2212}€{number}"),
            3 => format!("{number}-"),
            _ => format!("{number} DR"),
        }
    }

    const FORMATS: [NumberFormat; 3] = [Us, Eu, EuSpace];

    proptest! {
        /// However a bank writes an amount, it comes back the same.
        #[test]
        fn any_amount_comes_back(cents in -10_000_000_000i64..10_000_000_000, f in 0usize..3, style in 0usize..30) {
            let value = Decimal::new(cents, 2);
            let text = written(value, FORMATS[f], style);
            prop_assert_eq!(parse_amount(&text, FORMATS[f]).map(Amount::value), Some(value), "{}", text);
        }

        /// In the wrong number format an amount is unreadable, never different.
        #[test]
        fn a_wrong_format_never_changes_an_amount(cents in -10_000_000_000i64..10_000_000_000, f in 0usize..3, g in 0usize..3, style in 0usize..30) {
            let value = Decimal::new(cents, 2);
            let text = written(value, FORMATS[f], style);
            if let Some(read) = parse_amount(&text, FORMATS[g]) {
                prop_assert_eq!(read.value(), value, "{} as {}", text, FORMATS[g]);
            }
        }

        /// Whatever a file holds, reading it doesn't crash.
        #[test]
        fn any_text_is_safe(s in "\\PC{0,24}", bytes in proptest::collection::vec(any::<u8>(), 0..200)) {
            for f in FORMATS {
                parse_amount(&s, f);
            }
            DateFormat::detect([s.as_str()].into_iter(), true).parse(&s);
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), &bytes).unwrap();
            let _ = CsvFile::read(file.path(), 1);
            let _ = crate::services::CsvLayout::read(file.path(), None);
        }

        /// Whatever is above the headers, and whatever the first rows leave out
        #[test]
        fn the_headers_are_found(
            above in proptest::collection::vec(0usize..5, 0..6),
            rows in proptest::collection::vec((0u32..28, -90_000i64..90_000, 0usize..4), 1..12),
            header in 0usize..4,
        ) {
            let header = ["Date,Description,Amount,Balance", "Posting Date,Details,Total,Saldo",
                "Transaction Date,Payee,Debit,Credit", "Datum,Text,Betrag,Saldo"][header];
            let mut lines: Vec<String> = above.iter().map(|&i| ["", "My Bank", "Account,Checking",
                "Period,12/01/2026,12/27/2026", "Ending balance as of 12/27/2026,,\"2,994.51\""][i].into()).collect();
            let start = lines.len();
            lines.push(header.into());
            for &(day, cents, without) in &rows {
                let amount = Decimal::new(cents, 2);
                let date = format!("12/{:02}/2026", day + 1);
                // Pending, or without an amount. The last row always has both.
                lines.push(match without {
                    1 => format!(",SHOP,{amount:.2},"),
                    2 => format!("{date},SHOP,,"),
                    3 => format!("Pending,SHOP,{amount:.2},"),
                    _ => format!("{date},SHOP,{amount:.2},{amount:.2}"),
                });
            }
            lines.push("12/01/2026,SHOP,-5.00,95.00".into());
            let file = tempfile::NamedTempFile::new().unwrap();
            std::fs::write(file.path(), lines.join("\r\n")).unwrap();
            let found = CsvFile::find_start(file.path()).unwrap() as usize;
            // Empty lines above the headers are skipped either way.
            prop_assert_eq!(lines[found..=start].iter().filter(|l| !l.is_empty()).count(), 1, "{:?}", lines);
        }

        /// A file with any day after the 12th is read right, whatever was expected.
        #[test]
        fn any_dates_come_back(days in proptest::collection::vec(0i64..20_000, 1..20), f in 0usize..DATE_FORMATS.len(), day_first: bool) {
            let start = NaiveDate::from_ymd_opt(1990, 1, 1).unwrap();
            let dates: Vec<NaiveDate> = days
                .iter()
                .map(|d| start + chrono::Duration::days(*d))
                .collect();
            prop_assume!(dates.iter().any(|d| d.day() > 12));
            let texts: Vec<String> = dates.iter().map(|d| d.format(DATE_FORMATS[f]).to_string()).collect();
            let format = DateFormat::detect(texts.iter().map(String::as_str), day_first);
            let read: Vec<_> = texts.iter().map(|t| format.parse(t)).collect();
            prop_assert_eq!(read, dates.into_iter().map(Some).collect::<Vec<_>>());
        }
    }
}
