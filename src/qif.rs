use crate::parser::Transaction;
use std::collections::HashSet;
use std::fmt;

#[derive(Debug, PartialEq)]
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

impl From<Transaction> for QifTransaction {
    fn from(transaction: Transaction) -> Self {
        QifTransaction {
            date: transaction.date,
            amount: transaction.amount,
            description: transaction.description,
            account: transaction.account,
        }
    }
}

impl From<&Transaction> for QifTransaction {
    fn from(transaction: &Transaction) -> Self {
        QifTransaction {
            date: transaction.date.clone(),
            amount: transaction.amount,
            description: transaction.description.clone(),
            account: transaction.account.clone(),
        }
    }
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

pub(crate) fn qif_trans_to_string(trans: &[QifTransaction], qif_account_key: &str) -> String {
    let trans = trans
        .iter()
        .map(|t| t.to_string())
        .collect::<Vec<String>>()
        .join("\n");
    format!("!Account\nN{qif_account_key}\n^\n{trans}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_transaction_owned_and_borrowed() {
        let tx = Transaction {
            date: "01.01.2026".to_string(),
            description: "Coffee".to_string(),
            account: "Expenses:Food".to_string(),
            amount: -4.5,
        };
        let from_ref = QifTransaction::from(&tx);
        let from_owned = QifTransaction::from(tx);
        assert_eq!(from_ref, from_owned);
        assert_eq!(from_owned.amount, -4.5);
    }

    #[test]
    fn display_formats_two_decimals_and_normalizes_neg_zero() {
        let t = QifTransaction {
            date: "01.01.2026".to_string(),
            amount: -0.0,
            description: "Zero".to_string(),
            account: "Expenses:Misc".to_string(),
        };
        assert!(t.to_string().contains("\nT0.00\n"));
    }

    #[test]
    fn dedup_preserves_order_and_removes_duplicates() {
        let a = QifTransaction {
            date: "01.01.2026".to_string(),
            amount: -10.0,
            description: "A".to_string(),
            account: "Expenses:A".to_string(),
        };
        let b = QifTransaction {
            date: "02.01.2026".to_string(),
            amount: -20.0,
            description: "B".to_string(),
            account: "Expenses:B".to_string(),
        };
        let a_dup = QifTransaction {
            date: "01.01.2026".to_string(),
            amount: -10.0,
            description: "A".to_string(),
            account: "Expenses:A".to_string(),
        };
        let result = dedup_transactions(vec![a, b, a_dup]);
        assert_eq!(result.len(), 2);
        assert_eq!(result[0].description, "A");
        assert_eq!(result[1].description, "B");
    }
}
