//! rule 型タグの式評価器(§5.3)。
//!
//! 文法は「算術式 比較演算子 算術式」のみ(例: `walk_minutes_from_station <= 10`、
//! `monthly_salary_yen >= regional_median_yen * 1.15`)。
//! 外部の式評価クレートは使わず、比較演算子と四則演算のみの小型パーサーを自前実装する
//! (`eval` 的な任意コード実行は禁止)。
//!
//! 値(ファクト)は呼び出し側が構造化済みの数値として渡す([`Facts`])。
//! 式中のファクトが渡されていない・計算結果が非有限になる場合、評価は
//! `None`(判定不能)となり **タグは付与されない**(推測禁止、§5.3)。

use crate::error::DictionaryError;
use std::collections::BTreeMap;

/// rule 式へ渡す構造化値(ファクト名 → 数値)。
/// 給与や駅徒歩分数などのパースは取り込み側の責務で、本エンジンは評価のみを行う。
pub type Facts = BTreeMap<String, f64>;

/// 比較演算子。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Comparator {
    /// `<=`
    Le,
    /// `>=`
    Ge,
    /// `<`
    Lt,
    /// `>`
    Gt,
    /// `==`
    Eq,
}

/// 四則演算子。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArithOp {
    Add,
    Sub,
    Mul,
    Div,
}

/// 算術式の AST。
#[derive(Debug, Clone)]
enum Arith {
    Number(f64),
    Fact(String),
    BinOp {
        op: ArithOp,
        lhs: Box<Arith>,
        rhs: Box<Arith>,
    },
}

/// 構文検証済みの rule 式(§5.3: YAML ロード時に構文検証し、不正な式は起動エラー)。
#[derive(Debug, Clone)]
pub struct RuleExpr {
    source: String,
    comparator: Comparator,
    lhs: Arith,
    rhs: Arith,
}

/// 字句。
#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Ident(String),
    Comparator(Comparator),
    Arith(ArithOp),
    LParen,
    RParen,
}

fn tokenize(source: &str) -> Result<Vec<Token>, DictionaryError> {
    let error = |reason: String| DictionaryError::Validation(format!("rule 式が不正: {reason}"));
    let mut tokens = Vec::new();
    let chars: Vec<char> = source.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        match ch {
            c if c.is_whitespace() => index += 1,
            '(' => {
                tokens.push(Token::LParen);
                index += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                index += 1;
            }
            '+' => {
                tokens.push(Token::Arith(ArithOp::Add));
                index += 1;
            }
            '-' => {
                tokens.push(Token::Arith(ArithOp::Sub));
                index += 1;
            }
            '*' => {
                tokens.push(Token::Arith(ArithOp::Mul));
                index += 1;
            }
            '/' => {
                tokens.push(Token::Arith(ArithOp::Div));
                index += 1;
            }
            '<' | '>' | '=' => {
                let next_is_eq = chars.get(index + 1) == Some(&'=');
                let comparator = match (ch, next_is_eq) {
                    ('<', true) => Comparator::Le,
                    ('>', true) => Comparator::Ge,
                    ('<', false) => Comparator::Lt,
                    ('>', false) => Comparator::Gt,
                    ('=', true) => Comparator::Eq,
                    // 外側の match で ch は '<' | '>' | '=' に限定済みのため、
                    // ここに到達するのは ('=', false) のみ
                    _ => {
                        return Err(error("`=` 単独は使えません(`==` を使う)".to_string()));
                    }
                };
                tokens.push(Token::Comparator(comparator));
                index += if next_is_eq { 2 } else { 1 };
            }
            c if c.is_ascii_digit() || c == '.' => {
                let start = index;
                while index < chars.len()
                    && (chars[index].is_ascii_digit() || chars[index] == '.' || chars[index] == '_')
                {
                    index += 1;
                }
                let literal: String = chars[start..index].iter().filter(|&&c| c != '_').collect();
                let value: f64 = literal
                    .parse()
                    .map_err(|_| error(format!("数値として解釈できません: {literal}")))?;
                tokens.push(Token::Number(value));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = index;
                while index < chars.len()
                    && (chars[index].is_ascii_alphanumeric() || chars[index] == '_')
                {
                    index += 1;
                }
                tokens.push(Token::Ident(chars[start..index].iter().collect()));
            }
            other => return Err(error(format!("使用できない文字: {other}"))),
        }
    }
    Ok(tokens)
}

/// 再帰下降パーサー。
struct Parser {
    tokens: Vec<Token>,
    position: usize,
}

impl Parser {
    fn error(reason: &str) -> DictionaryError {
        DictionaryError::Validation(format!("rule 式が不正: {reason}"))
    }

    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.position)
    }

    fn advance(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.position).cloned();
        if token.is_some() {
            self.position += 1;
        }
        token
    }

    /// arith := term (('+'|'-') term)*
    fn parse_arith(&mut self) -> Result<Arith, DictionaryError> {
        let mut lhs = self.parse_term()?;
        while let Some(Token::Arith(op @ (ArithOp::Add | ArithOp::Sub))) = self.peek() {
            let op = *op;
            self.position += 1;
            let rhs = self.parse_term()?;
            lhs = Arith::BinOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    /// term := factor (('*'|'/') factor)*
    fn parse_term(&mut self) -> Result<Arith, DictionaryError> {
        let mut lhs = self.parse_factor()?;
        while let Some(Token::Arith(op @ (ArithOp::Mul | ArithOp::Div))) = self.peek() {
            let op = *op;
            self.position += 1;
            let rhs = self.parse_factor()?;
            lhs = Arith::BinOp {
                op,
                lhs: Box::new(lhs),
                rhs: Box::new(rhs),
            };
        }
        Ok(lhs)
    }

    /// factor := number | ident | '(' arith ')'
    fn parse_factor(&mut self) -> Result<Arith, DictionaryError> {
        match self.advance() {
            Some(Token::Number(value)) => Ok(Arith::Number(value)),
            Some(Token::Ident(name)) => Ok(Arith::Fact(name)),
            Some(Token::LParen) => {
                let inner = self.parse_arith()?;
                match self.advance() {
                    Some(Token::RParen) => Ok(inner),
                    _ => Err(Self::error("閉じ括弧がありません")),
                }
            }
            _ => Err(Self::error("数値・ファクト名・括弧が必要です")),
        }
    }
}

impl RuleExpr {
    /// rule 式を構文検証して構築する。
    ///
    /// # Errors
    ///
    /// 構文が不正な場合は [`DictionaryError::Validation`] を返す。
    pub fn parse(source: &str) -> Result<Self, DictionaryError> {
        let tokens = tokenize(source)?;
        let mut parser = Parser {
            tokens,
            position: 0,
        };
        let lhs = parser.parse_arith()?;
        let Some(Token::Comparator(comparator)) = parser.advance() else {
            return Err(Parser::error("比較演算子(<=, >=, <, >, ==)が必要です"));
        };
        let rhs = parser.parse_arith()?;
        if parser.peek().is_some() {
            return Err(Parser::error("式の末尾に余分なトークンがあります"));
        }
        Ok(Self {
            source: source.to_string(),
            comparator,
            lhs,
            rhs,
        })
    }

    /// 元の式文字列。
    #[must_use]
    pub fn source(&self) -> &str {
        &self.source
    }

    /// ファクトを与えて評価する。
    /// 式中のファクトが不足している・計算結果が非有限の場合は `None`(判定不能 = 付与しない)。
    #[must_use]
    pub fn evaluate(&self, facts: &Facts) -> Option<bool> {
        let lhs = eval_arith(&self.lhs, facts)?;
        let rhs = eval_arith(&self.rhs, facts)?;
        if !lhs.is_finite() || !rhs.is_finite() {
            return None;
        }
        Some(match self.comparator {
            Comparator::Le => lhs <= rhs,
            Comparator::Ge => lhs >= rhs,
            Comparator::Lt => lhs < rhs,
            Comparator::Gt => lhs > rhs,
            Comparator::Eq => (lhs - rhs).abs() < f64::EPSILON,
        })
    }

    /// ファクト値を代入した説明用文字列(出自・explain 向け)。
    /// 例: `walk_minutes_from_station(8) <= 10`。不足ファクトは `名前(?)` になる。
    #[must_use]
    pub fn describe(&self, facts: &Facts) -> String {
        let comparator = match self.comparator {
            Comparator::Le => "<=",
            Comparator::Ge => ">=",
            Comparator::Lt => "<",
            Comparator::Gt => ">",
            Comparator::Eq => "==",
        };
        format!(
            "{} {comparator} {}",
            describe_arith(&self.lhs, facts),
            describe_arith(&self.rhs, facts)
        )
    }
}

fn eval_arith(arith: &Arith, facts: &Facts) -> Option<f64> {
    match arith {
        Arith::Number(value) => Some(*value),
        Arith::Fact(name) => facts.get(name).copied(),
        Arith::BinOp { op, lhs, rhs } => {
            let lhs = eval_arith(lhs, facts)?;
            let rhs = eval_arith(rhs, facts)?;
            Some(match op {
                ArithOp::Add => lhs + rhs,
                ArithOp::Sub => lhs - rhs,
                ArithOp::Mul => lhs * rhs,
                ArithOp::Div => lhs / rhs,
            })
        }
    }
}

fn describe_arith(arith: &Arith, facts: &Facts) -> String {
    match arith {
        Arith::Number(value) => format!("{value}"),
        Arith::Fact(name) => facts
            .get(name)
            .map_or_else(|| format!("{name}(?)"), |value| format!("{name}({value})")),
        Arith::BinOp { op, lhs, rhs } => {
            let op = match op {
                ArithOp::Add => "+",
                ArithOp::Sub => "-",
                ArithOp::Mul => "*",
                ArithOp::Div => "/",
            };
            format!(
                "({} {op} {})",
                describe_arith(lhs, facts),
                describe_arith(rhs, facts)
            )
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn facts(entries: &[(&str, f64)]) -> Facts {
        entries
            .iter()
            .map(|(name, value)| ((*name).to_string(), *value))
            .collect()
    }

    #[test]
    fn simple_comparison_evaluates() {
        let expr = RuleExpr::parse("walk_minutes_from_station <= 10").unwrap();
        assert_eq!(expr.source(), "walk_minutes_from_station <= 10");
        assert_eq!(
            expr.evaluate(&facts(&[("walk_minutes_from_station", 8.0)])),
            Some(true)
        );
        assert_eq!(
            expr.evaluate(&facts(&[("walk_minutes_from_station", 12.0)])),
            Some(false)
        );
    }

    #[test]
    fn missing_fact_is_unevaluable() {
        let expr = RuleExpr::parse("walk_minutes_from_station <= 10").unwrap();
        assert_eq!(expr.evaluate(&Facts::new()), None);
    }

    #[test]
    fn arithmetic_with_precedence_and_parens() {
        let expr = RuleExpr::parse("a + b * 2 >= (c - 1) / 2").unwrap();
        // 3 + 4*2 = 11 >= (9-1)/2 = 4
        assert_eq!(
            expr.evaluate(&facts(&[("a", 3.0), ("b", 4.0), ("c", 9.0)])),
            Some(true)
        );
    }

    #[test]
    fn design_example_salary_rule_works() {
        let expr = RuleExpr::parse("monthly_salary_yen >= regional_median_yen * 1.15").unwrap();
        assert_eq!(
            expr.evaluate(&facts(&[
                ("monthly_salary_yen", 250_000.0),
                ("regional_median_yen", 210_000.0)
            ])),
            Some(true)
        );
        assert_eq!(
            expr.evaluate(&facts(&[
                ("monthly_salary_yen", 220_000.0),
                ("regional_median_yen", 210_000.0)
            ])),
            Some(false)
        );
    }

    #[test]
    fn all_comparators_work() {
        assert_eq!(
            RuleExpr::parse("a < 2")
                .unwrap()
                .evaluate(&facts(&[("a", 1.0)])),
            Some(true)
        );
        assert_eq!(
            RuleExpr::parse("a > 2")
                .unwrap()
                .evaluate(&facts(&[("a", 1.0)])),
            Some(false)
        );
        assert_eq!(
            RuleExpr::parse("a >= 1")
                .unwrap()
                .evaluate(&facts(&[("a", 1.0)])),
            Some(true)
        );
        assert_eq!(
            RuleExpr::parse("a == 1")
                .unwrap()
                .evaluate(&facts(&[("a", 1.0)])),
            Some(true)
        );
        assert_eq!(
            RuleExpr::parse("a == 2")
                .unwrap()
                .evaluate(&facts(&[("a", 1.0)])),
            Some(false)
        );
    }

    #[test]
    fn non_finite_results_are_unevaluable() {
        let expr = RuleExpr::parse("a / b > 1").unwrap();
        assert_eq!(expr.evaluate(&facts(&[("a", 1.0), ("b", 0.0)])), None);
    }

    #[test]
    fn numeric_literals_allow_underscores_and_decimals() {
        let expr = RuleExpr::parse("a >= 210_000 * 1.15").unwrap();
        assert_eq!(expr.evaluate(&facts(&[("a", 300_000.0)])), Some(true));
    }

    #[test]
    fn describe_substitutes_fact_values() {
        let expr = RuleExpr::parse("monthly_salary_yen >= regional_median_yen * 1.15").unwrap();
        let described = expr.describe(&facts(&[("monthly_salary_yen", 250_000.0)]));
        assert_eq!(
            described,
            "monthly_salary_yen(250000) >= (regional_median_yen(?) * 1.15)"
        );
    }

    #[test]
    fn describe_covers_all_operators() {
        let all_facts = facts(&[("a", 1.0), ("b", 2.0)]);
        assert_eq!(
            RuleExpr::parse("a + b < 4").unwrap().describe(&all_facts),
            "(a(1) + b(2)) < 4"
        );
        assert_eq!(
            RuleExpr::parse("a <= 1").unwrap().describe(&all_facts),
            "a(1) <= 1"
        );
        assert_eq!(
            RuleExpr::parse("a - b > 0").unwrap().describe(&all_facts),
            "(a(1) - b(2)) > 0"
        );
        assert_eq!(
            RuleExpr::parse("a / b == 0.5")
                .unwrap()
                .describe(&all_facts),
            "(a(1) / b(2)) == 0.5"
        );
    }

    #[test]
    fn syntax_errors_are_rejected_at_parse_time() {
        for source in [
            "",
            "a",
            "a <=",
            "<= 10",
            "a = 10",
            "a <= 10 20",
            "a <= (10",
            "a ! 10",
            "a <= 10.0.0",
            "a <= b <= c",
        ] {
            let result = RuleExpr::parse(source);
            assert!(result.is_err(), "受理されてはならない式: {source}");
            assert!(
                result.unwrap_err().to_string().contains("rule 式が不正"),
                "エラーメッセージ不一致: {source}"
            );
        }
    }
}
