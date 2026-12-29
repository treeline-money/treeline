//! How a bank's file is put together, worked out from the file itself: where it starts,
//! which column is which, and how it writes numbers. What it doesn't settle is left
//! open, for a person to choose.

use std::path::Path;

use anyhow::Result;
use serde::Serialize;

use super::csv_file::{find_header, is_date, parse_amount, CsvFile};
use super::import::NumberFormat;

#[derive(Debug, Serialize)]
pub struct CsvLayout {
    /// The column names. Made up ("Column 1") if the file has none.
    pub headers: Vec<String>,
    /// Lines above the headers, such as a summary
    pub skip_rows: u32,
    pub columns: DetectedColumns,
    pub number_format: NumberFormat,
}

/// What the columns hold, as far as the file tells
#[derive(Debug, Default, Serialize)]
pub struct DetectedColumns {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub amount: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub debit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance: Option<String>,
    /// What the bank calls each kind of spending
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

impl CsvLayout {
    /// `skip_rows` is worked out too if it's None.
    pub fn read(path: &Path, skip_rows: Option<u32>) -> Result<Self> {
        let skip_rows = match skip_rows {
            Some(rows) => rows,
            None => CsvFile::find_start(path)?,
        };
        let file = CsvFile::read(path, skip_rows)?;
        let mut columns = by_name(&file.headers);
        by_content(&file, &mut columns);
        Ok(Self {
            skip_rows,
            number_format: number_format(&file, &columns),
            columns,
            headers: file.headers,
        })
    }
}

impl DetectedColumns {
    fn has(&self, header: &str) -> bool {
        [
            &self.date,
            &self.amount,
            &self.description,
            &self.debit,
            &self.credit,
            &self.balance,
            &self.category,
        ]
        .iter()
        .any(|c| c.as_deref() == Some(header))
    }

    fn has_amounts(&self) -> bool {
        self.amount.is_some() || self.debit.is_some() || self.credit.is_some()
    }
}

fn by_name(headers: &[String]) -> DetectedColumns {
    let mut found = DetectedColumns::default();
    let find = |found: &DetectedColumns, patterns: &[&str]| {
        find_header(headers, patterns, |h| !found.has(h)).cloned()
    };

    found.date = find(
        &found,
        &[
            "date",
            "transaction date",
            "trans date",
            "txn date",
            "posted",
            "post date",
            "dt",
        ],
    );

    const DEBIT: &[&str] = &["debit", "dr", "withdrawal", "withdrawals"];
    const CREDIT: &[&str] = &["credit", "cr", "deposit", "deposits"];
    let is = |h: &str, kind: &[&str]| find_header(&[h.to_string()], kind, |_| true).is_some();

    // Prefer a single amount column. "Debit Amount" holds only half of them.
    found.amount = find_header(
        headers,
        &["amount", "amt", "total", "transaction amount"],
        |h| !found.has(h) && is(h, DEBIT) == is(h, CREDIT),
    )
    .cloned();
    if found.amount.is_none() {
        found.debit = find(&found, DEBIT);
        found.credit = find(&found, CREDIT);
    }
    found.balance = find(&found, &["balance", "running", "saldo"]);
    found.description = find(
        &found,
        &[
            "description",
            "desc",
            "memo",
            "payee",
            "merchant",
            "details",
            "narration",
            "narrative",
        ],
    )
    .or_else(|| find(&found, &["name", "type", "ref", "reference", "category"]));
    found.category = find(&found, &["category", "kategorie", "catégorie"]);
    found
}

/// Columns whose names don't say what they hold, or that have no names
fn by_content(file: &CsvFile, found: &mut DetectedColumns) {
    const SAMPLE: usize = 1000;
    let rows: Vec<_> = file
        .rows
        .iter()
        .filter_map(|r| r.fields.as_ref())
        .take(SAMPLE)
        .collect();
    let cells = |column: usize| {
        rows.iter()
            .filter_map(move |r| r.get(column))
            .map(str::trim)
            .filter(|c| !c.is_empty())
    };
    let nearly_all = |column: usize, fits: &dyn Fn(&str) -> bool| {
        let filled = cells(column).count();
        filled * 2 >= rows.len().max(1)
            && cells(column).filter(|c| fits(c)).count() * 5 >= filled * 4
    };
    let free = |found: &DetectedColumns| -> Vec<usize> {
        (0..file.headers.len())
            .filter(|&i| !found.has(&file.headers[i]))
            .collect()
    };
    let name = |column: usize| Some(file.headers[column].clone());

    if found.date.is_none() {
        let date = free(found).into_iter().find(|&i| nearly_all(i, &is_date));
        found.date = date.and_then(name);
    }

    if !found.has_amounts() {
        // Without any cents it's more likely a check or card number.
        let has_cents = |i: usize| cells(i).any(|c| read(c).is_some_and(|v| v.scale() > 0));
        let numbers: Vec<usize> = free(found)
            .into_iter()
            .filter(|&i| nearly_all(i, &|c| read(c).is_some()) && has_cents(i))
            .collect();
        // One of several can only be the amount if another one adds it up.
        let adds_up = |amount: usize, balance: usize| {
            let row = |r: &csv::StringRecord| Some((read(r.get(amount)?)?, read(r.get(balance)?)?));
            let pairs: Vec<_> = rows.iter().filter_map(|r| row(r)).collect();
            let fits = pairs
                .windows(2)
                .filter(|w| {
                    let change = (w[0].1 - w[1].1).abs();
                    change == w[0].0.abs() || change == w[1].0.abs()
                })
                .count();
            pairs.len() > 2 && fits * 5 >= (pairs.len() - 1) * 4
        };
        if let [amount] = numbers[..] {
            found.amount = name(amount);
        } else {
            let pairs: Vec<(usize, usize)> = numbers
                .iter()
                .flat_map(|&a| numbers.iter().map(move |&b| (a, b)))
                .filter(|&(a, b)| a != b && adds_up(a, b))
                .collect();
            if let [(amount, balance)] = pairs[..] {
                found.amount = name(amount);
                found.balance = found.balance.take().or(name(balance));
            }
        }
    }

    if found.description.is_none() {
        let letters = |&i: &usize| -> usize {
            cells(i)
                .map(|c| c.chars().filter(|c| c.is_alphabetic()).count())
                .sum()
        };
        let text = free(found).into_iter().max_by_key(letters);
        found.description = text.filter(|i| letters(i) > 0).and_then(name);
    }
}

/// The value of an amount, however it's written. Enough to tell what a column holds.
fn read(cell: &str) -> Option<rust_decimal::Decimal> {
    FORMATS
        .iter()
        .find_map(|&f| Some(parse_amount(cell, f)?.value()))
}

const FORMATS: [NumberFormat; 3] = [NumberFormat::Us, NumberFormat::Eu, NumberFormat::EuSpace];

/// The one that can read the most amounts. In a wrong one they're unreadable.
fn number_format(file: &CsvFile, columns: &DetectedColumns) -> NumberFormat {
    let amounts: Vec<usize> = [&columns.amount, &columns.debit, &columns.credit]
        .into_iter()
        .flatten()
        .filter_map(|name| file.headers.iter().position(|h| h == name))
        .collect();
    let readable = |format: NumberFormat| {
        file.rows
            .iter()
            .filter_map(|r| r.fields.as_ref())
            .flat_map(|r| amounts.iter().filter_map(|&i| r.get(i)))
            .filter(|cell| parse_amount(cell, format).is_some())
            .count()
    };
    let mut best = (NumberFormat::Us, readable(NumberFormat::Us));
    for format in [NumberFormat::Eu, NumberFormat::EuSpace] {
        let count = readable(format);
        if count > best.1 {
            best = (format, count);
        }
    }
    best.0
}
