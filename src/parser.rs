use crate::config::{get_header_name, match_description, Config, Format};
use crate::qif::QifTransaction;
use crate::Input;
use anyhow::{bail, Context, Result};
use csv::ReaderBuilder;
use encoding_rs::Encoding;
use glob::glob;
use log::{debug, trace, warn};
use regex::Regex;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

static RE_WRONG_DESC: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[;,\s]+").unwrap());
static RE_QUOTES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[\"']+"#).unwrap());
static RE_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\d,.\-]+").unwrap());
static RE_COMMA_DOT: LazyLock<Regex> = LazyLock::new(|| Regex::new("[,.]").unwrap());

#[derive(Debug)]
pub struct Transaction {
    pub(crate) date: String,
    pub(crate) description: String,
    pub(crate) account: String,
    pub(crate) amount: f64,
}

impl Transaction {
    pub fn is_valid(&self) -> bool {
        !self.date.is_empty() && !self.description.is_empty() && self.amount != 0.0
    }

    pub fn from(
        config: &Config,
        format: &Format,
        data: &HashMap<&str, &str>,
    ) -> Option<Transaction> {
        let date = format
            .date
            .iter()
            .find_map(|k| data.get(k.as_str()).copied())
            .unwrap_or_default()
            .to_string();

        let raw_amount = format
            .amount
            .iter()
            .find_map(|k| data.get(k.as_str()).copied())
            .unwrap_or_default();

        let parsed_amount = match parse_float(raw_amount) {
            Some(parsed) => parsed,
            None => {
                if !raw_amount.trim().is_empty() {
                    warn!("Failed to parse amount '{}'", raw_amount);
                }
                0.0
            }
        };

        let dc_value = format
            .debit_credit
            .iter()
            .find_map(|k| data.get(k.as_str()).copied());

        let amount = compute_signed_amount(parsed_amount, dc_value, &format.credit_values);

        let descs: Vec<&str> = format
            .description
            .iter()
            .filter_map(|desc| data.get(desc.as_str()).copied())
            .collect();

        let description = fix_description(descs);

        if config
            .skip_descriptions
            .iter()
            .any(|skip_desc| match_description(&description, skip_desc))
        {
            trace!("Skipping transaction: '{}'", description);
            return None;
        }

        let account = config.get_account(&description).to_string();

        let tran = Transaction {
            date,
            description,
            account,
            amount,
        };

        if !tran.is_valid() {
            warn!(
                "Failed to process: transaction is invalid (empty date/description or zero amount). data: {data:?} -> processed transaction: {tran:?}"
            );
            return None;
        }

        Some(tran)
    }
}

fn compute_signed_amount(amount: f64, debit_credit: Option<&str>, credit_values: &[String]) -> f64 {
    match debit_credit {
        Some(value) => {
            if credit_values
                .iter()
                .any(|cv| cv.eq_ignore_ascii_case(value.trim()))
            {
                amount
            } else {
                -amount.abs()
            }
        }
        None => amount,
    }
}

pub(crate) fn fix_description(descs: Vec<&str>) -> String {
    let description = descs.join(" ");
    let description = RE_QUOTES.replace_all(&description, "");
    RE_WRONG_DESC
        .replace_all(&description, " ")
        .trim()
        .to_string()
}

pub(crate) fn parse_float(text: &str) -> Option<f64> {
    let cleaned = RE_NUMBER.replace_all(text, "");
    let seps: Vec<(usize, char)> = cleaned
        .char_indices()
        .filter(|&(_, c)| c == ',' || c == '.')
        .collect();

    let normalized = match seps.len() {
        0 => cleaned.into_owned(),
        1 => RE_COMMA_DOT.replace(&cleaned, ".").into_owned(),
        _ => {
            let first_sep = seps[0].1;
            let all_same = seps.iter().all(|&(_, c)| c == first_sep);
            let last_sep_idx = seps.last().unwrap().0;
            let trailing_digits = cleaned[last_sep_idx + 1..].len();

            if all_same && trailing_digits == 3 {
                // All separators are thousands separators (e.g. "1,000,000" or "1.000.000")
                cleaned.chars().filter(|&c| c != ',' && c != '.').collect()
            } else {
                // Keep only the last separator as decimal point (e.g. "1,234,567.89")
                let mut out = String::with_capacity(cleaned.len());
                for (i, c) in cleaned.char_indices() {
                    if c == ',' || c == '.' {
                        if i == last_sep_idx {
                            out.push('.');
                        }
                    } else {
                        out.push(c);
                    }
                }
                out
            }
        }
    };

    normalized.parse().ok()
}

pub(crate) fn decode_bytes(bytes: &[u8], encoding_label: Option<&str>) -> Result<String> {
    let decoded = match encoding_label {
        Some(label) => {
            let encoding = Encoding::for_label(label.as_bytes())
                .with_context(|| format!("Unsupported encoding '{label}'"))?;
            let (cow, _, had_errors) = encoding.decode(bytes);
            if had_errors {
                warn!("Encountered malformed byte sequences while decoding as '{label}'");
            }
            cow.into_owned()
        }
        None => String::from_utf8(bytes.to_vec())
            .context("Failed to decode file as UTF-8 (configure 'encoding' in format if needed)")?,
    };
    Ok(decoded
        .strip_prefix('\u{feff}')
        .unwrap_or(&decoded)
        .to_string())
}

pub fn get_files(path: &Path) -> Vec<PathBuf> {
    let pattern = path.join("**").join("*.csv");
    let pattern_str = match pattern.to_str() {
        Some(s) => s,
        None => return vec![],
    };

    match glob(pattern_str) {
        Ok(paths) => paths.filter_map(Result::ok).collect(),
        Err(_) => vec![],
    }
}

pub fn get_input_files(input: &Input) -> Vec<PathBuf> {
    match input {
        Input::Path(path) => collect_paths(path),
        Input::String(_) => vec![],
    }
}

fn collect_paths(path: &Path) -> Vec<PathBuf> {
    if path.is_dir() {
        get_files(path)
    } else {
        vec![path.to_owned()]
    }
}

fn get_qif_trans_from_string_with_delimiter(
    context: &str,
    config: &Config,
    delimiter: u8,
    format: &Format,
    account_from: &str,
) -> Option<Vec<QifTransaction>> {
    let mut rdr = ReaderBuilder::new()
        .delimiter(delimiter)
        .from_reader(context.as_bytes());

    let raw_headers = match rdr.headers() {
        Ok(h) => h.clone(),
        Err(err) => {
            trace!(
                "Failed to read CSV headers for delimiter (byte {}): {:?}",
                delimiter,
                err
            );
            return None;
        }
    };

    if raw_headers.len() <= 1 {
        trace!(
            "CSV has too few columns (headers count: {}) for delimiter (byte {})",
            raw_headers.len(),
            delimiter
        );
        return None;
    }

    let headers: Vec<String> = raw_headers.iter().map(get_header_name).collect();

    let find_first_header = |candidates: &[String]| -> Option<usize> {
        candidates
            .iter()
            .find_map(|c| headers.iter().position(|h| h == c))
    };

    let date_idx = find_first_header(&format.date);
    let amount_idx = find_first_header(&format.amount);
    let desc_indices: Vec<usize> = format
        .description
        .iter()
        .filter_map(|c| headers.iter().position(|h| h == c))
        .collect();
    let debit_credit_idx = find_first_header(&format.debit_credit);

    if date_idx.is_none() || amount_idx.is_none() || desc_indices.is_empty() {
        trace!(
            "CSV headers {:?} did not match required format '{}' columns for delimiter (byte {})",
            headers,
            format.name,
            delimiter
        );
        return None;
    }

    let mut data = vec![];

    for (row_idx, record_result) in rdr.records().enumerate() {
        let record = match record_result {
            Ok(r) => r,
            Err(err) => {
                warn!("Failed to parse CSV row {}: {}", row_idx + 2, err);
                continue;
            }
        };

        let date = date_idx
            .and_then(|i| record.get(i))
            .unwrap_or_default()
            .to_string();

        let amount_str = amount_idx.and_then(|i| record.get(i)).unwrap_or_default();
        let parsed_amount = match parse_float(amount_str) {
            Some(parsed) => parsed,
            None => {
                if !amount_str.trim().is_empty() {
                    warn!(
                        "Failed to parse amount '{}' on CSV row {}",
                        amount_str,
                        row_idx + 2
                    );
                }
                0.0
            }
        };

        let amount = compute_signed_amount(
            parsed_amount,
            debit_credit_idx.and_then(|i| record.get(i)),
            &format.credit_values,
        );

        let descs: Vec<&str> = desc_indices.iter().filter_map(|&i| record.get(i)).collect();
        let description = fix_description(descs);

        if config
            .skip_descriptions
            .iter()
            .any(|skip_desc| match_description(&description, skip_desc))
        {
            trace!("Skipping transaction: '{}'", description);
            continue;
        }

        let account = config.get_account(&description).to_string();

        let transaction = Transaction {
            date,
            description,
            account,
            amount,
        };

        if !transaction.is_valid() {
            warn!(
                "Failed to process row {}: transaction is invalid (empty date/description or zero amount): {:?}",
                row_idx + 2,
                transaction
            );
            continue;
        }

        if account_from == transaction.account {
            warn!(
                "Transaction has the same source and destination account (self-transfer): {transaction:?}"
            );
        }
        data.push(QifTransaction::from(transaction));
    }

    Some(data)
}

fn get_qif_trans_from_string(
    context: &str,
    config: &Config,
    format: &Format,
    account_from: &str,
) -> Result<Vec<QifTransaction>> {
    let context = context.strip_prefix('\u{feff}').unwrap_or(context);
    if format.delimiter.is_empty() {
        bail!("Format '{}' has no delimiters configured.", format.name);
    }

    for delimiter in &format.delimiter {
        if delimiter.is_empty() {
            bail!(
                "Format '{}' contains an empty string as a delimiter.",
                format.name
            );
        }
        if delimiter.len() != 1 || !delimiter.is_ascii() {
            bail!(
                "Format '{}' contains invalid delimiter '{}': must be a single ASCII character.",
                format.name,
                delimiter
            );
        }

        let delim_byte = delimiter.as_bytes()[0];
        trace!(
            "Trying delimiter '{}' for format '{}'",
            delimiter,
            format.name
        );

        if let Some(res) = get_qif_trans_from_string_with_delimiter(
            context,
            config,
            delim_byte,
            format,
            account_from,
        ) {
            trace!(
                "Successfully parsed {} transactions using delimiter '{}' for format '{}'",
                res.len(),
                delimiter,
                format.name
            );
            return Ok(res);
        } else {
            trace!(
                "Delimiter '{}' for format '{}' did not match CSV headers",
                delimiter,
                format.name
            );
        }
    }

    bail!(
        "Failed to parse any transactions using the configured delimiters {:?} for format '{}'.",
        format.delimiter,
        format.name
    );
}

fn read_and_parse_file(
    path: &Path,
    config: &Config,
    format: &Format,
    account_from: &str,
) -> Result<Vec<QifTransaction>> {
    trace!("Reading {}", path.display());
    let bytes = fs::read(path)
        .with_context(|| format!("file or folder \"{}\" does not exist", path.display()))?;
    let content = decode_bytes(&bytes, format.encoding.as_deref())?;

    let trans = get_qif_trans_from_string(&content, config, format, account_from)?;
    debug!(
        "Parsed {} transactions from file '{}'",
        trans.len(),
        path.display()
    );
    Ok(trans)
}

pub(crate) fn get_qif_trans(
    input: &Input,
    config: &Config,
    format: &Format,
    account_from: &str,
) -> Result<Vec<QifTransaction>> {
    match input {
        Input::String(content) => get_qif_trans_from_string(content, config, format, account_from),
        Input::Path(path) => collect_paths(path)
            .into_iter()
            .map(|p| read_and_parse_file(&p, config, format, account_from))
            .collect::<Result<Vec<Vec<QifTransaction>>>>()
            .map(|nested| nested.into_iter().flatten().collect()),
    }
}

pub fn get_qif_trans_from_csv(
    files: &[PathBuf],
    config: &Config,
    format: &str,
    account_from: &str,
) -> Result<Vec<QifTransaction>> {
    let format = config.get_format(format)?;
    let mut trans = Vec::new();
    for file in files {
        match read_and_parse_file(file, config, format, account_from) {
            Ok(file_trans) => trans.extend(file_trans),
            Err(err) => {
                warn!("Failed to parse file {}: {:?}", file.display(), err);
            }
        }
    }
    Ok(trans)
}

#[cfg(test)]
mod tests {
    use super::*;

    mod parse_float_tests {
        use super::parse_float;

        #[test]
        fn two_decimals() {
            let expected = Some(12345.67);
            assert_eq!(parse_float("12,345.67"), expected);
            assert_eq!(parse_float("12 345.67"), expected);
            assert_eq!(parse_float("12345.67"), expected);

            assert_eq!(parse_float("12.345,67"), expected);
            assert_eq!(parse_float("12 345,67"), expected);
            assert_eq!(parse_float("12345,67"), expected);
        }

        #[test]
        fn one_decimal() {
            let expected = Some(12345.60);
            assert_eq!(parse_float("12,345.6"), expected);
            assert_eq!(parse_float("12 345.6"), expected);
            assert_eq!(parse_float("12345.6"), expected);

            assert_eq!(parse_float("12.345,6"), expected);
            assert_eq!(parse_float("12 345,6"), expected);
            assert_eq!(parse_float("12345,6"), expected);
        }

        #[test]
        fn no_decimals() {
            let expected = Some(12345.00);
            assert_eq!(parse_float("12 345"), expected);
            assert_eq!(parse_float("12345"), expected);
        }

        #[test]
        fn no_thousands() {
            let expected = Some(12.345);
            assert_eq!(parse_float("12,345"), expected);
            assert_eq!(parse_float("12.345"), expected);
        }

        #[test]
        fn negative() {
            let expected = Some(-12345.67);
            assert_eq!(parse_float("-12,345.67"), expected);
            assert_eq!(parse_float("-12 345.67"), expected);
            assert_eq!(parse_float("-12345.67"), expected);
            assert_eq!(parse_float("-12.345,67"), expected);
            assert_eq!(parse_float("-12 345,67"), expected);
            assert_eq!(parse_float("-12345,67"), expected);

            assert_eq!(parse_float("-12 345"), Some(-12345.00));
            assert_eq!(parse_float("-12345"), Some(-12345.00));
        }

        #[test]
        fn millions_and_multiple_thousands() {
            assert_eq!(parse_float("1,234,567.89"), Some(1234567.89));
            assert_eq!(parse_float("1.234.567,89"), Some(1234567.89));
            assert_eq!(parse_float("-1,234,567.89"), Some(-1234567.89));
            assert_eq!(parse_float("-1.234.567,89"), Some(-1234567.89));
            assert_eq!(parse_float("1,000,000"), Some(1000000.0));
            assert_eq!(parse_float("1.000.000"), Some(1000000.0));
        }

        #[test]
        fn invalid() {
            assert_eq!(parse_float(""), None);
            assert_eq!(parse_float("abc"), None);
        }
    }

    mod fix_description_tests {
        use super::fix_description;

        #[test]
        fn simple() {
            assert_eq!(fix_description(vec!["234", "abc"]), "234 abc");
            assert_eq!(fix_description(vec!["234  ", "\tabc"]), "234 abc");
            assert_eq!(
                fix_description(vec!["'234'", "'abc'", "'34'"]),
                "234 abc 34"
            );
        }

        #[test]
        fn trims_leading_trailing_and_whitespace_only() {
            assert_eq!(fix_description(vec!["  ;hello;  ", "  "]), "hello");
            assert_eq!(fix_description(vec!["   ", "\t;,"]), "");
        }
    }

    #[test]
    fn decode_bytes_utf8_bom_and_windows_1252() {
        let utf8_bom = b"\xEF\xBB\xBFDate;Details;Amount\n01.01.2026;B\xC3\xA4ckerei;4,50\n";
        let decoded = decode_bytes(utf8_bom, None).unwrap();
        assert!(decoded.starts_with("Date;"));
        assert!(decoded.contains("Bäckerei"));

        let win1252 = b"Date;Details;Amount\n01.01.2026;B\xE4ckerei M\xFCller;4,50\n";
        assert!(decode_bytes(win1252, None).is_err());
        let decoded_win = decode_bytes(win1252, Some("windows-1252")).unwrap();
        assert!(decoded_win.contains("Bäckerei Müller"));

        assert!(decode_bytes(b"abc", Some("not-a-real-encoding")).is_err());
    }
}
