use anyhow::{Context, Result};
use log::{trace, warn};
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

static RE_WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\w+").unwrap());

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

pub(crate) fn get_header_name(header: &str) -> String {
    let words: Vec<&str> = RE_WORD.find_iter(header).map(|mat| mat.as_str()).collect();
    words.join("_").to_lowercase()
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

fn deserialize_header_vec<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let vec = Vec::<String>::deserialize(deserializer)?;
    Ok(vec.into_iter().map(|s| get_header_name(&s)).collect())
}

fn default_imbalance_account() -> String {
    String::from("Imbalance-EUR")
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

#[derive(Serialize, Deserialize, Debug)]
pub struct Format {
    pub name: String,
    pub delimiter: Vec<String>,
    #[serde(deserialize_with = "deserialize_header_vec")]
    pub description: Vec<String>,
    #[serde(deserialize_with = "deserialize_header_vec")]
    pub date: Vec<String>,
    #[serde(
        default = "default_format_amount",
        deserialize_with = "deserialize_header_vec"
    )]
    pub amount: Vec<String>,
    #[serde(
        default = "default_format_debit_credit",
        deserialize_with = "deserialize_header_vec"
    )]
    pub debit_credit: Vec<String>,
    #[serde(default = "default_format_credit_values")]
    pub credit_values: Vec<String>,
    #[serde(default)]
    pub encoding: Option<String>,
}

pub fn get_config(path: &Path) -> Result<Config> {
    let contents = fs::read_to_string(path)
        .with_context(|| format!("Failed to read config file '{}'", path.display()))?;
    serde_json::from_str(&contents)
        .with_context(|| format!("Failed to parse config file '{}'", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_name_normalization() {
        assert_eq!(get_header_name("a B c"), "a_b_c");
        assert_eq!(get_header_name("a,. 'B! c'"), "a_b_c");
        assert_eq!(
            get_header_name("Auftraggeber/Empfänger"),
            "auftraggeber_empfänger"
        );
    }

    #[test]
    fn get_account_respects_mapping_order() {
        let cfg: Config = serde_json::from_str(
            r#"{
                "formats": [],
                "qif_aliases": {},
                "skip_descriptions": [],
                "mappings": [
                    ["Expenses:Specific", ["amazon prime"]],
                    ["Expenses:General", ["amazon"]]
                ]
            }"#,
        )
        .unwrap();

        assert_eq!(cfg.get_account("Amazon Prime Video"), "Expenses:Specific");
        assert_eq!(cfg.get_account("Amazon Marketplace"), "Expenses:General");
        assert_eq!(cfg.get_account("Unknown"), "Imbalance-EUR");
    }

    #[test]
    fn get_format_errors_on_unknown() {
        let cfg: Config = serde_json::from_str(
            r#"{
                "formats": [{"name": "Known", "delimiter": [";"], "description": ["d"], "date": ["dt"]}],
                "qif_aliases": {},
                "skip_descriptions": [],
                "mappings": []
            }"#,
        )
        .unwrap();

        assert!(cfg.get_format("Known").is_ok());
        assert!(cfg.get_format("Missing").is_err());
    }

    #[test]
    fn get_config_missing_file_includes_path_context() {
        let err = get_config(Path::new("/nonexistent/path/config.json")).unwrap_err();
        assert!(err.to_string().contains("/nonexistent/path/config.json"));
    }
}
