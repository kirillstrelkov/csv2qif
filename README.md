# CSV2QIF

Application which converts CSV format to QIF and categorizes transactions based on a config file.

Example usage with [config from tests](tests/public/config.json):

```bash
csv2qif /tmp/my_bank.csv /tmp/out.qif -c tests/public/config.json -f 'Bank A' -a bank_a
```

## Notes

Old Python version can be found at https://github.com/kirillstrelkov/csv2qif/tree/main_py

## Config file

Config file contains information about how to parse transactions from CSV file and how to format transaction in QIF file. See [test config](tests/public/config.json) for example.

Here is overview of keys in config file:

| key               | comment                                                                                                                |
| ----------------- | ---------------------------------------------------------------------------------------------------------------------- |
| formats           | config for CSV file from one bank                                                                                      |
| qif_aliases       | QIF account name, shortcut which can be used with `-a` flag                                                            |
| skip_descriptions | Transactions which contain these text or match regexp will be skipped                                                  |
| mappings          | QIF account name and list of texts/pattern that will be matched transactions to this account. **NOTE:** order matters. |
| default_account   | Optional fallback QIF account for unmapped transactions (defaults to `"Imbalance-EUR"`)                                |

Each format object under `formats` supports the following keys:

| format key    | type            | comment                                                                                         |
| ------------- | --------------- | ----------------------------------------------------------------------------------------------- |
| name          | string          | Name/identifier of the format (referenced with `-f` option)                                     |
| delimiter     | array of string | List of single-character ASCII delimiters to try (e.g. `[";"]` or `[","]`)                      |
| description   | array of string | List of CSV header names to build the description from                                          |
| date          | array of string | List of CSV header names to extract the transaction date from                                   |
| amount        | array of string | List of CSV header names to extract the amount from (defaults to `["amount"]` if not specified) |
| debit_credit  | array of string | Optional list of CSV header names for debit/credit indicator (defaults to `["debit_credit"]`)   |
| credit_values | array of string | Optional list of values treated as credit in `debit_credit` column (defaults to `["K"]`)        |
| encoding      | string          | Optional character encoding label (e.g. `"windows-1252"`, `"iso-8859-1"`; defaults to UTF-8)    |

_Note:_ All header names in `description`, `date`, and `amount` are automatically normalized into lowercase snake_case (e.g., `"Auftraggeber/Empfänger"` is matched as `"auftraggeber_empfänger"`).

Config example:

```json
{
  "formats": [
    {
      "name": "Bank A",
      "delimiter": [";"],
      "description": ["details", "beneficiary_payer"],
      "date": ["date"]
    },
    {
      "name": "Bank B",
      "delimiter": [","],
      "description": ["booking_text"],
      "date": ["transaction_date"]
    },
    {
      "name": "Bank C",
      "delimiter": [";"],
      "description": [
        "Auftraggeber/Empfänger",
        "Buchungstext",
        "Verwendungszweck"
      ],
      "date": ["Wertstellungsdatum"],
      "amount": ["Betrag"]
    }
  ],
  "qif_aliases": {
    "bank_a": "Assets:Current Assets:Bank A",
    "bank_b": "Assets:Current Assets:Bank B",
    "bank_c": "Assets:Current Assets:Bank C"
  },
  "skip_descriptions": ["Opening balance", "Turnover", "closing balance"],
  "mappings": [
    ["Expenses:Bank Service Charge", ["Norris and Sons", "Lee"]],
    ["Income:Salary", ["Smith PLC"]],
    ["Expenses:Medical", ["medical", "hospital"]],
    ["Expenses:Sport", ["sport"]]
  ]
}
```

## Help

```bash
$ csv2qif --help
Convert CSV file to QIF file.

Usage: csv2qif [OPTIONS] --format <FORMAT> --account <ACCOUNT> --config <CONFIG> <INPUT> <OUTPUT>

Arguments:
  <INPUT>   Path to input CSV file or directory
  <OUTPUT>  Path to output QIF file

Options:
  -f, --format <FORMAT>        Format to be used from config file
  -a, --account <ACCOUNT>      Key in qif_aliases which is used as account name in QIF file
  -c, --config <CONFIG>        Path to config file
  -d, --dedup                  Deduplicate identical transactions (same date, amount, and description)
  -l, --log-level <LOG_LEVEL>  Log level (overrides RUST_LOG when explicitly specified; defaults to info) [possible values: error, warn, info, debug, trace]
  -h, --help                   Print help
  -V, --version                Print version
```

## Development

### Get coverage

#### Install libraries

```bash
cargo install cargo-llvm-cov --locked
```

#### Run coverage

```bash
make cov
```
