use anyhow::{bail, Context, Result};
use csv::ReaderBuilder;
use encoding_rs::Encoding;
use glob::glob;
use lazy_static::lazy_static;
use log::{debug, info, trace, warn};
use rayon::prelude::*;
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};

lazy_static! {
    static ref RE_WRONG_DESC: Regex = Regex::new(r"[;,\s]+").unwrap();
    static ref RE_QUOTES: Regex = Regex::new(r#"[\"']+"#).unwrap();
    static ref RE_NUMBER: Regex = Regex::new(r"[^\d,.\-]+").unwrap();
    static ref RE_COMMA_DOT: Regex = Regex::new("[,.]").unwrap();
    static ref RE_WORD: Regex = Regex::new(r"\w+").unwrap();
}

#[derive(Debug)]
pub struct DescPattern {
    pub string: String,
    regex: Option<Regex>,
}

pub fn match_description(description: &str, pattern: &DescPattern) -> bool {
    if description.contains(&pattern.string) {
        return true;
    }

    match pattern.regex {
        Some(ref regex) => regex.is_match(description),
        None => false,
    }
}

fn fix_description(descs: Vec<&str>) -> String {
    let description = descs.join(" ");
    let description = RE_QUOTES.replace_all(&description, "");
    RE_WRONG_DESC
        .replace_all(&description, " ")
        .trim()
        .to_string()
}

fn map_string_to_regexps(strings: &[String]) -> Vec<DescPattern> {
    strings
        .iter()
        .map(|s| {
            let pattern = format!("(?i){s}");
            let re = match Regex::new(&pattern) {
                Ok(r) => Some(r),
                Err(err) => {
                    warn!(
                        "Invalid regex pattern '{}': {}. Falling back to literal substring match.",
                        s, err
                    );
                    None
                }
            };
            DescPattern {
                string: s.to_string(),
                regex: re,
            }
        })
        .collect()
}

fn deserialize_description_vec<'de, D>(deserializer: D) -> Result<Vec<DescPattern>, D::Error>
where
    D: Deserializer<'de>,
{
    let old_vec = Vec::<String>::deserialize(deserializer)?;
    Ok(map_string_to_regexps(&old_vec))
}

fn deserialize_description_list<'de, D>(
    deserializer: D,
) -> Result<Vec<(String, Vec<DescPattern>)>, D::Error>
where
    D: Deserializer<'de>,
{
    let old_mappings = Vec::<(String, Vec<String>)>::deserialize(deserializer)?;
    let new_mappings = old_mappings
        .into_iter()
        .map(|(key, values)| (key, map_string_to_regexps(&values)))
        .collect();

    Ok(new_mappings)
}

fn default_imbalance_account() -> String {
    String::from("Imbalance-EUR")
}

#[derive(Deserialize, Debug)]
pub struct Config {
    pub formats: Vec<Format>,
    pub qif_aliases: HashMap<String, String>,
    #[serde(deserialize_with = "deserialize_description_vec")]
    pub skip_descriptions: Vec<DescPattern>,
    #[serde(deserialize_with = "deserialize_description_list")]
    pub mappings: Vec<(String, Vec<DescPattern>)>,
    #[serde(default = "default_imbalance_account")]
    pub default_account: String,
}

impl Config {
    pub fn get_account(&self, description: &str) -> &str {
        for (account, descs) in &self.mappings {
            for desc in descs {
                if match_description(description, desc) {
                    trace!(
                        "Mapped description '{}' to account '{}'",
                        description,
                        account
                    );
                    return account;
                }
            }
        }
        warn!(
            "No mapping found for description '{}', falling back to '{}'",
            description, self.default_account
        );
        &self.default_account
    }

    pub fn get_format(&self, name: &str) -> Result<&Format> {
        self.formats
            .iter()
            .find(|f| f.name == name)
            .with_context(|| format!("Failed to find format config for '{name}'"))
    }
}

fn deserialize_header_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let vec = Vec::<String>::deserialize(deserializer)?;
    Ok(vec.into_iter().map(|s| get_header_name(&s)).collect())
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Format {
    name: String,
    delimiter: Vec<String>,
    #[serde(deserialize_with = "deserialize_header_vec")]
    description: Vec<String>,
    #[serde(deserialize_with = "deserialize_header_vec")]
    date: Vec<String>,
    #[serde(
        default = "default_format_amount",
        deserialize_with = "deserialize_header_vec"
    )]
    amount: Vec<String>,
    #[serde(
        default = "default_format_debit_credit",
        deserialize_with = "deserialize_header_vec"
    )]
    debit_credit: Vec<String>,
    #[serde(default = "default_format_credit_values")]
    credit_values: Vec<String>,
    #[serde(default)]
    encoding: Option<String>,
}

fn default_format_amount() -> Vec<String> {
    vec![String::from("amount")]
}

fn default_format_debit_credit() -> Vec<String> {
    vec![String::from("debit_credit")]
}

fn default_format_credit_values() -> Vec<String> {
    vec![String::from("K")]
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Options {
    pub dedup: bool,
}

#[derive(Debug)]
pub enum Input {
    String(String),
    Path(PathBuf),
}

#[derive(Debug)]
pub struct Transaction {
    date: String,
    description: String,
    account: String,
    increase: f64,
    decrease: f64,
}

impl Transaction {
    pub fn is_valid(&self) -> bool {
        !self.date.is_empty()
            && !self.description.is_empty()
            && (self.increase != 0.0 || self.decrease != 0.0)
    }

    pub fn from(
        config: &Config,
        format: &Format,
        data: &HashMap<&str, &str>,
    ) -> Option<Transaction> {
        let mut date = String::new();
        for date_key in &format.date {
            if let Some(&date_value) = data.get(date_key.as_str()) {
                date = date_value.to_string();
                break;
            }
        }

        let mut amount: f64 = 0.0;
        for amount_key in &format.amount {
            if let Some(&value) = data.get(amount_key.as_str()) {
                amount = match parse_float(value) {
                    Some(parsed) => parsed,
                    None => {
                        warn!(
                            "Failed to parse amount '{}' for column '{}'",
                            value, amount_key
                        );
                        0.0
                    }
                };
                break;
            }
        }

        let mut increase = 0.0;
        let mut decrease = 0.0;

        let dc_value = format
            .debit_credit
            .iter()
            .find_map(|k| data.get(k.as_str()).copied());

        match dc_value {
            Some(value) => {
                if format
                    .credit_values
                    .iter()
                    .any(|cv| cv.eq_ignore_ascii_case(value.trim()))
                {
                    increase = amount;
                } else {
                    decrease = amount.abs();
                }
            }
            None => {
                if amount >= 0.0 {
                    increase = amount;
                } else {
                    decrease = amount.abs();
                }
            }
        }

        let descs: Vec<&str> = format
            .description
            .iter()
            .filter_map(|desc| data.get(desc.as_str()))
            .copied()
            .collect();

        let description = fix_description(descs);

        for skip_desc in &config.skip_descriptions {
            if match_description(&description, skip_desc) {
                trace!(
                    "Skipping transaction matching pattern '{}': '{}'",
                    skip_desc.string,
                    description
                );
                return None;
            }
        }

        let account = config.get_account(&description).to_string();

        let tran = Transaction {
            date,
            description,
            account,
            increase,
            decrease,
        };

        if !tran.is_valid() {
            warn!("Failed to process: transaction is invalid (empty date/description or zero amount). data: {data:?} -> processed transaction: {tran:?}");
            return None;
        }

        Some(tran)
    }
}

#[derive(Debug)]
pub struct QifTransaction {
    pub date: String,
    pub amount: f64,
    pub description: String,
    pub account: String,
}

impl fmt::Display for QifTransaction {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        let amount = if self.amount == 0.0 { 0.0 } else { self.amount };
        write!(
            f,
            "!Type:Bank\nD{}\nT{:.2}\nP{}\nL{}\n^",
            self.date, amount, self.description, self.account
        )
    }
}

impl QifTransaction {
    pub fn from(transaction: &Transaction) -> QifTransaction {
        QifTransaction {
            date: transaction.date.to_owned(),
            amount: if transaction.increase > 0.0 {
                transaction.increase
            } else {
                -transaction.decrease
            },
            description: transaction.description.to_owned(),
            account: transaction.account.clone(),
        }
    }
}

pub fn get_config(path: &Path) -> Result<Config> {
    let mut file = File::open(path)?;
    let mut contents = String::new();
    file.read_to_string(&mut contents)?;
    Ok(serde_json::from_str(&contents)?)
}

pub fn get_qif_trans_from_csv(
    files: &[PathBuf],
    config: &Config,
    format: &str,
    account_from: &str,
) -> Result<Vec<QifTransaction>> {
    let format = config.get_format(format)?;
    let trans = files
        .into_par_iter()
        .flat_map(|file| {
            let input = Input::Path(file.to_owned());
            match get_qif_trans(&input, config, format, account_from) {
                Ok(trans) => trans,
                Err(err) => {
                    warn!("Failed to parse file {}: {:?}", file.display(), err);
                    vec![]
                }
            }
        })
        .collect();
    Ok(trans)
}

fn parse_float(text: &str) -> Option<f64> {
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

fn get_header_name(header: &str) -> String {
    let words: Vec<&str> = RE_WORD.find_iter(header).map(|mat| mat.as_str()).collect();
    words.join("_").to_lowercase()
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
        Input::Path(path) => {
            if path.is_dir() {
                get_files(path)
            } else {
                vec![path.to_owned()]
            }
        }
        _ => vec![],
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
        let amount = match parse_float(amount_str) {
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

        let mut increase = 0.0;
        let mut decrease = 0.0;

        match debit_credit_idx.and_then(|i| record.get(i)) {
            Some(value) => {
                if format
                    .credit_values
                    .iter()
                    .any(|cv| cv.eq_ignore_ascii_case(value.trim()))
                {
                    increase = amount;
                } else {
                    decrease = amount.abs();
                }
            }
            None => {
                if amount >= 0.0 {
                    increase = amount;
                } else {
                    decrease = amount.abs();
                }
            }
        }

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
            increase,
            decrease,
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
            warn!("Transaction has the same source and destination account (self-transfer): {transaction:?}");
        }
        data.push(transaction);
    }

    Some(data.into_iter().map(|t| QifTransaction::from(&t)).collect())
}

fn decode_bytes(bytes: &[u8], encoding_label: Option<&str>) -> Result<String> {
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

fn get_qif_trans(
    input: &Input,
    config: &Config,
    format: &Format,
    account_from: &str,
) -> Result<Vec<QifTransaction>> {
    match input {
        Input::String(content) => get_qif_trans_from_string(content, config, format, account_from),
        Input::Path(path) => get_input_files(&Input::Path(path.to_owned()))
            .into_iter()
            .map(|p| {
                trace!("Reading {}", p.display());
                let bytes = fs::read(&p).with_context(|| {
                    format!("file or folder \"{}\" does not exist", p.display())
                })?;
                let content = decode_bytes(&bytes, format.encoding.as_deref())?;

                let trans = get_qif_trans_from_string(&content, config, format, account_from)?;
                debug!(
                    "Parsed {} transactions from file '{}'",
                    trans.len(),
                    p.display()
                );
                Ok(trans)
            })
            .collect::<Result<Vec<Vec<QifTransaction>>>>()
            .map(|nested| nested.into_iter().flatten().collect()),
    }
}

fn qif_trans_to_string(trans: &[QifTransaction], qif_account_key: &str) -> String {
    let trans = trans
        .iter()
        .map(|t| t.to_string())
        .collect::<Vec<String>>()
        .join("\n");
    format!("!Account\nN{qif_account_key}\n^\n{trans}")
}

pub fn dedup_transactions(trans: Vec<QifTransaction>) -> Vec<QifTransaction> {
    let mut seen = HashSet::new();
    trans
        .into_iter()
        .filter(|t| {
            let amount_key = format!("{:.2}", if t.amount == 0.0 { 0.0 } else { t.amount });
            seen.insert((t.date.clone(), amount_key, t.description.clone()))
        })
        .collect()
}

pub fn csv2qif(input: &Input, config: &Config, format: &str, account_key: &str) -> Result<String> {
    csv2qif_with_options(input, config, format, account_key, Options::default())
}

pub fn csv2qif_with_options(
    input: &Input,
    config: &Config,
    format: &str,
    account_key: &str,
    options: Options,
) -> Result<String> {
    let qif_account_key = match config.qif_aliases.get(account_key) {
        Some(k) => k,
        None => bail!("Missing QIF alias mapping for account key: '{account_key}'"),
    };
    let format = config.get_format(format)?;

    info!("Using '{qif_account_key}' and {format:?} to process {input:?}");

    let mut qif_trans = get_qif_trans(input, config, format, qif_account_key)?;
    let parsed_count = qif_trans.len();

    if options.dedup {
        qif_trans = dedup_transactions(qif_trans);
        let removed = parsed_count - qif_trans.len();
        if removed > 0 {
            info!("Removed {removed} duplicate transaction(s)");
        }
    }

    let unmapped = qif_trans
        .iter()
        .filter(|t| t.account == config.default_account)
        .count();
    info!(
        "Processed {} transaction(s) ({} unmapped -> '{}')",
        qif_trans.len(),
        unmapped,
        config.default_account
    );

    Ok(qif_trans_to_string(&qif_trans, qif_account_key))
}

#[cfg(test)]
mod tests {

    mod parse_float {
        use crate::parse_float;

        #[test]
        fn two_decimals() {
            let expected = Some(12345.67);
            // dot as decimal separator
            assert_eq!(parse_float("12,345.67"), expected);
            assert_eq!(parse_float("12 345.67"), expected);
            assert_eq!(parse_float("12345.67"), expected);

            // comma as decimal separator
            assert_eq!(parse_float("12.345,67"), expected);
            assert_eq!(parse_float("12 345,67"), expected);
            assert_eq!(parse_float("12345,67"), expected);
        }

        #[test]
        fn one_decimal() {
            let expected = Some(12345.60);
            // dot as decimal separator
            assert_eq!(parse_float("12,345.6"), expected);
            assert_eq!(parse_float("12 345.6"), expected);
            assert_eq!(parse_float("12345.6"), expected);

            // comma as decimal separator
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
            {
                let expected = Some(-12345.67);
                // dot as decimal separator
                assert_eq!(parse_float("-12,345.67"), expected);
                assert_eq!(parse_float("-12 345.67"), expected);
                assert_eq!(parse_float("-12345.67"), expected);

                // comma as decimal separator
                assert_eq!(parse_float("-12.345,67"), expected);
                assert_eq!(parse_float("-12 345,67"), expected);
                assert_eq!(parse_float("-12345,67"), expected);
            }

            {
                let expected = Some(-12345.00);
                assert_eq!(parse_float("-12 345"), expected);
                assert_eq!(parse_float("-12345"), expected);
            }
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

    mod get_header_name {
        use crate::get_header_name;

        #[test]
        fn spaces() {
            assert_eq!(get_header_name("a B c"), "a_b_c");
        }

        #[test]
        fn special_chars() {
            assert_eq!(get_header_name("a,. 'B! c'"), "a_b_c");
        }
    }

    mod fix_description {
        use crate::fix_description;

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

    mod bug_fixes {
        use crate::{csv2qif, Config, Input, QifTransaction};

        fn sample_config() -> Config {
            serde_json::from_str(
                r#"{
                    "formats": [
                        {
                            "name": "TestBank",
                            "delimiter": [";", ","],
                            "description": ["details"],
                            "date": ["date"],
                            "amount": ["amount"]
                        },
                        {
                            "name": "BadDelim",
                            "delimiter": [";;"],
                            "description": ["details"],
                            "date": ["date"],
                            "amount": ["amount"]
                        }
                    ],
                    "qif_aliases": {
                        "test": "Assets:Test"
                    },
                    "skip_descriptions": ["Opening balance", "[invalid-regex"],
                    "mappings": [
                        ["Expenses:Food", ["Grocery"]],
                        ["Expenses:Literal", ["[unclosed"]]
                    ]
                }"#,
            )
            .unwrap()
        }

        #[test]
        fn qif_formats_amount_with_two_decimals() {
            let t = QifTransaction {
                date: "01.01.2026".to_string(),
                amount: 10.5,
                description: "Test".to_string(),
                account: "Expenses:Food".to_string(),
            };
            assert!(t.to_string().contains("\nT10.50\n"));

            let whole = QifTransaction {
                date: "01.01.2026".to_string(),
                amount: -100.0,
                description: "Test".to_string(),
                account: "Expenses:Food".to_string(),
            };
            assert!(whole.to_string().contains("\nT-100.00\n"));
        }

        #[test]
        fn duplicate_csv_headers_do_not_clobber_first_column() {
            let config = sample_config();
            let csv = "Date;Details;Amount;Amount\n01.01.2026;Grocery store;12,50;999,99\n";
            let qif =
                csv2qif(&Input::String(csv.to_string()), &config, "TestBank", "test").unwrap();
            assert!(qif.contains("\nT12.50\n"));
            assert!(!qif.contains("999.99"));
        }

        #[test]
        fn all_skipped_csv_succeeds_with_empty_transactions() {
            let config = sample_config();
            let csv = "Date;Details;Amount\n01.01.2026;Opening balance;100,00\n";
            let qif =
                csv2qif(&Input::String(csv.to_string()), &config, "TestBank", "test").unwrap();
            assert_eq!(qif, "!Account\nNAssets:Test\n^\n");
        }

        #[test]
        fn invalid_regex_falls_back_to_literal_match() {
            let config = sample_config();
            let csv = "Date;Details;Amount\n01.01.2026;Payment [unclosed tag;15,00\n";
            let qif =
                csv2qif(&Input::String(csv.to_string()), &config, "TestBank", "test").unwrap();
            assert!(qif.contains("\nLExpenses:Literal\n"));
        }

        #[test]
        fn multi_char_delimiter_returns_error() {
            let config = sample_config();
            let csv = "Date;;Details;;Amount\n01.01.2026;;Grocery;;10,00\n";
            let err =
                csv2qif(&Input::String(csv.to_string()), &config, "BadDelim", "test").unwrap_err();
            assert!(err.to_string().contains("invalid delimiter"));
        }

        #[test]
        fn whitespace_only_description_is_rejected() {
            let config = sample_config();
            let csv = "Date;Details;Amount\n01.01.2026;   ;10,00\n";
            let qif =
                csv2qif(&Input::String(csv.to_string()), &config, "TestBank", "test").unwrap();
            assert_eq!(qif, "!Account\nNAssets:Test\n^\n");
        }

        #[test]
        fn millions_amount_in_csv() {
            let config = sample_config();
            let csv = "Date;Details;Amount\n01.01.2026;Grocery;1.234.567,89\n";
            let qif =
                csv2qif(&Input::String(csv.to_string()), &config, "TestBank", "test").unwrap();
            assert!(qif.contains("\nT1234567.89\n"));
        }
    }

    mod config_and_features {
        use crate::{csv2qif, csv2qif_with_options, decode_bytes, Config, Input, Options};

        #[test]
        fn default_account_fallback_and_custom() {
            // Current default behavior: omits default_account -> "Imbalance-EUR"
            let default_cfg: Config = serde_json::from_str(
                r#"{
                    "formats": [{"name": "B", "delimiter": [";"], "description": ["details"], "date": ["date"]}],
                    "qif_aliases": {"a": "Assets:A"},
                    "skip_descriptions": [],
                    "mappings": []
                }"#,
            )
            .unwrap();
            assert_eq!(default_cfg.get_account("Unknown"), "Imbalance-EUR");

            // New behavior: custom default_account
            let custom_cfg: Config = serde_json::from_str(
                r#"{
                    "formats": [{"name": "B", "delimiter": [";"], "description": ["details"], "date": ["date"]}],
                    "qif_aliases": {"a": "Assets:A"},
                    "skip_descriptions": [],
                    "mappings": [],
                    "default_account": "Imbalance-USD"
                }"#,
            )
            .unwrap();
            assert_eq!(custom_cfg.get_account("Unknown"), "Imbalance-USD");
        }

        #[test]
        fn debit_credit_default_and_custom() {
            // Current default behavior: column "Debit/Credit", credit = "K"
            let default_cfg: Config = serde_json::from_str(
                r#"{
                    "formats": [{"name": "B", "delimiter": [";"], "description": ["details"], "date": ["date"]}],
                    "qif_aliases": {"a": "Assets:A"},
                    "skip_descriptions": [],
                    "mappings": []
                }"#,
            )
            .unwrap();
            let csv =
                "Date;Details;Amount;Debit/Credit\n01.01.2026;Pay;10,00;K\n02.01.2026;Buy;5,00;D\n";
            let qif = csv2qif(&Input::String(csv.to_string()), &default_cfg, "B", "a").unwrap();
            assert!(qif.contains("\nT10.00\n"));
            assert!(qif.contains("\nT-5.00\n"));

            // New behavior: custom debit_credit column and credit_values
            let custom_cfg: Config = serde_json::from_str(
                r#"{
                    "formats": [{
                        "name": "B",
                        "delimiter": [";"],
                        "description": ["details"],
                        "date": ["date"],
                        "debit_credit": ["Direction"],
                        "credit_values": ["CR", "C"]
                    }],
                    "qif_aliases": {"a": "Assets:A"},
                    "skip_descriptions": [],
                    "mappings": []
                }"#,
            )
            .unwrap();
            let csv2 =
                "Date;Details;Amount;Direction\n01.01.2026;Pay;10,00;CR\n02.01.2026;Buy;5,00;DR\n";
            let qif2 = csv2qif(&Input::String(csv2.to_string()), &custom_cfg, "B", "a").unwrap();
            assert!(qif2.contains("\nT10.00\n"));
            assert!(qif2.contains("\nT-5.00\n"));
        }

        #[test]
        fn encoding_utf8_bom_and_windows_1252() {
            // UTF-8 with BOM (default encoding = None)
            let utf8_bom = b"\xEF\xBB\xBFDate;Details;Amount\n01.01.2026;B\xC3\xA4ckerei;4,50\n";
            let decoded = decode_bytes(utf8_bom, None).unwrap();
            assert!(decoded.starts_with("Date;"));
            assert!(decoded.contains("Bäckerei"));

            // Windows-1252 (0xE4 = 'ä', 0xFC = 'ü')
            let win1252 = b"Date;Details;Amount\n01.01.2026;B\xE4ckerei M\xFCller;4,50\n";
            assert!(decode_bytes(win1252, None).is_err());
            let decoded_win = decode_bytes(win1252, Some("windows-1252")).unwrap();
            assert!(decoded_win.contains("Bäckerei Müller"));

            // Unknown encoding returns error
            assert!(decode_bytes(b"abc", Some("not-a-real-encoding")).is_err());
        }

        #[test]
        fn dedup_off_by_default_and_on_when_enabled() {
            let cfg: Config = serde_json::from_str(
                r#"{
                    "formats": [{"name": "B", "delimiter": [";"], "description": ["details"], "date": ["date"]}],
                    "qif_aliases": {"a": "Assets:A"},
                    "skip_descriptions": [],
                    "mappings": []
                }"#,
            )
            .unwrap();
            let csv = "Date;Details;Amount\n01.01.2026;Coffee;3,50\n01.01.2026;Coffee;3,50\n02.01.2026;Coffee;3,50\n";
            let input = Input::String(csv.to_string());

            // Default (dedup = false) preserves duplicates
            let with_dups = csv2qif(&input, &cfg, "B", "a").unwrap();
            assert_eq!(with_dups.matches("!Type:Bank").count(), 3);

            // With dedup = true removes exact duplicates
            let deduped =
                csv2qif_with_options(&input, &cfg, "B", "a", Options { dedup: true }).unwrap();
            assert_eq!(deduped.matches("!Type:Bank").count(), 2);
        }
    }
}
