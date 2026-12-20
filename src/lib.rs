pub mod config;
pub mod parser;
pub mod qif;

pub use config::{get_config, match_description, Config, DescPattern, Format};
pub use parser::{get_files, get_input_files, get_qif_trans_from_csv, Transaction};
pub use qif::{dedup_transactions, QifTransaction};

use anyhow::{bail, Result};
use log::info;
use std::path::PathBuf;

#[derive(Debug)]
pub enum Input {
    String(String),
    Path(PathBuf),
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Options {
    pub dedup: bool,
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

    let mut qif_trans = parser::get_qif_trans(input, config, format, qif_account_key)?;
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

    Ok(qif::qif_trans_to_string(&qif_trans, qif_account_key))
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn duplicate_csv_headers_do_not_clobber_first_column() {
        let config = sample_config();
        let csv = "Date;Details;Amount;Amount\n01.01.2026;Grocery store;12,50;999,99\n";
        let qif = csv2qif(&Input::String(csv.to_string()), &config, "TestBank", "test").unwrap();
        assert!(qif.contains("\nT12.50\n"));
        assert!(!qif.contains("999.99"));
    }

    #[test]
    fn all_skipped_csv_succeeds_with_empty_transactions() {
        let config = sample_config();
        let csv = "Date;Details;Amount\n01.01.2026;Opening balance;100,00\n";
        let qif = csv2qif(&Input::String(csv.to_string()), &config, "TestBank", "test").unwrap();
        assert_eq!(qif, "!Account\nNAssets:Test\n^\n");
    }

    #[test]
    fn invalid_regex_falls_back_to_literal_match() {
        let config = sample_config();
        let csv = "Date;Details;Amount\n01.01.2026;Payment [unclosed tag;15,00\n";
        let qif = csv2qif(&Input::String(csv.to_string()), &config, "TestBank", "test").unwrap();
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
        let qif = csv2qif(&Input::String(csv.to_string()), &config, "TestBank", "test").unwrap();
        assert_eq!(qif, "!Account\nNAssets:Test\n^\n");
    }

    #[test]
    fn millions_amount_in_csv() {
        let config = sample_config();
        let csv = "Date;Details;Amount\n01.01.2026;Grocery;1.234.567,89\n";
        let qif = csv2qif(&Input::String(csv.to_string()), &config, "TestBank", "test").unwrap();
        assert!(qif.contains("\nT1234567.89\n"));
    }

    #[test]
    fn missing_alias_or_format_returns_error() {
        let config = sample_config();
        let input = Input::String("Date;Details;Amount\n01.01.2026;Grocery;10,00\n".to_string());
        assert!(csv2qif(&input, &config, "TestBank", "missing_alias").is_err());
        assert!(csv2qif(&input, &config, "MissingFormat", "test").is_err());
    }

    #[test]
    fn default_account_fallback_and_custom() {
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

        let with_dups = csv2qif(&input, &cfg, "B", "a").unwrap();
        assert_eq!(with_dups.matches("!Type:Bank").count(), 3);

        let deduped =
            csv2qif_with_options(&input, &cfg, "B", "a", Options { dedup: true }).unwrap();
        assert_eq!(deduped.matches("!Type:Bank").count(), 2);
    }
}
