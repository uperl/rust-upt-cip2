//! Comparing module versions with the versions a distribution requires.
//!
//! Perl can do this itself, but only from 5.10 on without modules from CPAN,
//! and these are the checks that decide which of those to install.

use std::cmp::Ordering;

use anyhow::{Context, Result, bail};

/// A version as a list of numbers, following `version.pm`: `1.5` is a decimal,
/// equal to `v1.500.0`, while `v1.5` and `1.5.0` are lists already.
fn parse(text: &str) -> Result<Vec<u64>> {
    let text = text.trim();
    // A module without a version satisfies only "any version".
    if text.is_empty() || text == "undef" {
        return Ok(vec![0]);
    }
    let digits = text.replace('_', "");
    let list = digits.strip_prefix('v').unwrap_or(&digits);
    let number = |part: &str| -> Result<u64> {
        if !part.bytes().all(|b| b.is_ascii_digit()) {
            bail!("'{text}' is not a version");
        }
        if part.is_empty() {
            return Ok(0);
        }
        part.parse()
            .with_context(|| format!("'{text}' is not a version"))
    };

    if digits.starts_with('v') || list.matches('.').count() > 1 {
        return list.split('.').map(number).collect();
    }
    let (whole, fraction) = list.split_once('.').unwrap_or((list, ""));
    let mut parts = vec![number(whole)?];
    number(&fraction.chars().take(1).collect::<String>())?;
    for group in fraction.as_bytes().chunks(3) {
        parts.push(number(&format!("{:0<3}", String::from_utf8_lossy(group)))?);
    }
    Ok(parts)
}

fn compare(a: &[u64], b: &[u64]) -> Ordering {
    let at = |list: &[u64], i| list.get(i).copied().unwrap_or(0);
    (0..a.len().max(b.len()))
        .map(|i| at(a, i).cmp(&at(b, i)))
        .find(|order| order.is_ne())
        .unwrap_or(Ordering::Equal)
}

/// Whether `installed` meets `required`: a minimum version, or a list of
/// conditions such as `>= 1.2, != 1.5, < 2`.
pub fn satisfied(required: &str, installed: &str) -> Result<bool> {
    let installed = parse(installed)?;
    for condition in required.split(',') {
        let condition = condition.trim();
        let version = condition.trim_start_matches(['<', '>', '=', '!']);
        let operator = &condition[..condition.len() - version.len()];
        let order = compare(&installed, &parse(version)?);
        let met = match operator {
            "" | ">=" => order.is_ge(),
            ">" => order.is_gt(),
            "<=" => order.is_le(),
            "<" => order.is_lt(),
            "==" => order.is_eq(),
            "!=" => order.is_ne(),
            _ => bail!("'{required}' is not a version requirement"),
        };
        if !met {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_perl_does() {
        for (required, installed) in [
            ("0", "undef"),
            ("0", "0.01"),
            ("1.5", "1.50"),
            ("1.10", "1.9"),
            ("1.302015", "1.302214"),
            ("5.008004", "5.8.4"),
            ("v1.2.3", "1.002003"),
            ("0.98", "0.98_01"),
            ("7.12", "7.70"),
            (">= 1.2, != 1.5, < 2", "1.6"),
            ("== 3", "3.0"),
        ] {
            assert!(
                satisfied(required, installed).unwrap(),
                "{required} {installed}"
            );
        }
        for (required, installed) in [
            ("0.01", "undef"),
            ("1.9", "1.10"),
            ("5.010", "5.8.9"),
            ("v1.10.0", "v1.9.0"),
            (">= 1.2, != 1.5, < 2", "1.5"),
            (">= 1.2, != 1.5, < 2", "2.0"),
            ("> 1", "1"),
        ] {
            assert!(
                !satisfied(required, installed).unwrap(),
                "{required} {installed}"
            );
        }
    }

    #[test]
    fn nonsense_is_an_error() {
        for (required, installed) in [("latest", "1"), ("=> 1", "1"), ("1", "1.x"), ("1", "1.0é")]
        {
            assert!(
                satisfied(required, installed).is_err(),
                "{required} {installed}"
            );
        }
    }
}
