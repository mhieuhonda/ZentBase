//! Bộ máy tính toán G3: formula, lookup, rollup.
//!
//! Formula là interpreter an toàn (không `eval` tuỳ ý): parser đệ quy hạ
//! chỉ số (Pratt) cho biểu thức số học và so sánh, giới hạn độ sâu và thời
//! gian; các hàm được tra theo bảng trắng (ROADMAP — rủi ro chính).

use std::collections::HashMap;

use serde_json::Value;

use crate::data::{FieldRow, TableSchema};

// ---------- parser ----------

/// Token của biểu thức formula.
#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    /// Tên biến (tên trường khác trong cùng bảng).
    Ident(String),
    Op(&'static str),
    LParen,
    RParen,
}

fn tokenize(input: &str) -> Result<Vec<Tok>, String> {
    let mut toks = vec![];
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' | '\n' | '\r' => i += 1,
            '0'..='9' | '.' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_digit() || chars[i] == '.') {
                    i += 1;
                }
                let s: String = chars[start..i].iter().collect();
                let n: f64 = s.parse().map_err(|_| format!("số không hợp lệ: {s}"))?;
                toks.push(Tok::Num(n));
            }
            'a'..='z' | 'A'..='Z' | '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                toks.push(Tok::Ident(chars[start..i].iter().collect()));
            }
            '+' | '-' | '*' | '/' | '%' | '<' | '>' | '=' | '!' => {
                // Hai ký tự: <= >= != == ; một ký tự còn lại giữ nguyên.
                let two: String = chars[i..(i + 2).min(chars.len())].iter().collect();
                match two.as_str() {
                    "<=" | ">=" | "!=" | "==" => {
                        toks.push(Tok::Op(match two.as_str() {
                            "<=" => "<=",
                            ">=" => ">=",
                            "!=" => "!=",
                            _ => "==",
                        }));
                        i += 2;
                    }
                    _ => {
                        let op = match c {
                            '+' => "+",
                            '-' => "-",
                            '*' => "*",
                            '/' => "/",
                            '%' => "%",
                            '<' => "<",
                            '>' => ">",
                            _ => return Err(format!("toán tử không hỗ trợ: {c}")),
                        };
                        toks.push(Tok::Op(op));
                        i += 1;
                    }
                }
            }
            '(' => {
                toks.push(Tok::LParen);
                i += 1;
            }
            ')' => {
                toks.push(Tok::RParen);
                i += 1;
            }
            _ => return Err(format!("ký tự không hợp lệ: {c}")),
        }
    }
    Ok(toks)
}

/// AST của formula.
#[derive(Debug, Clone)]
pub enum Expr {
    Num(f64),
    Var(String),
    Bin(&'static str, Box<Expr>, Box<Expr>),
}

/// Độ ưu tiên của toán tử: so sánh (0) < cộng trừ (1) < nhân chia (2).
fn op_prec(op: &str) -> Option<u8> {
    match op {
        "<" | ">" | "<=" | ">=" | "==" | "!=" => Some(0),
        "+" | "-" => Some(1),
        "*" | "/" | "%" => Some(2),
        _ => None,
    }
}

/// Pratt parser: `min_prec` giữ đúng độ ưu tiên — `1 + 2 * 3` thành 7.
fn parse_expr(toks: &[Tok], pos: &mut usize, min_prec: u8, depth: usize) -> Result<Expr, String> {
    if depth > 16 {
        return Err("biểu thức quá sâu (tối đa 16 tầng)".into());
    }
    let mut left = parse_atom(toks, pos, depth)?;
    while *pos < toks.len() {
        let Some(Tok::Op(op)) = toks.get(*pos) else {
            break;
        };
        let Some(prec) = op_prec(op) else { break };
        if prec < min_prec {
            break;
        }
        *pos += 1;
        let right = parse_expr(toks, pos, prec + 1, depth + 1)?;
        left = Expr::Bin(op, Box::new(left), Box::new(right));
    }
    Ok(left)
}

fn parse_atom(toks: &[Tok], pos: &mut usize, depth: usize) -> Result<Expr, String> {
    if depth > 16 {
        return Err("biểu thức quá sâu (tối đa 16 tầng)".into());
    }
    match toks.get(*pos) {
        Some(Tok::Num(n)) => {
            *pos += 1;
            Ok(Expr::Num(*n))
        }
        Some(Tok::Ident(name)) => {
            *pos += 1;
            Ok(Expr::Var(name.clone()))
        }
        Some(Tok::Op("-")) => {
            *pos += 1;
            // Unary trừ: 0 - x.
            let atom = parse_atom(toks, pos, depth + 1)?;
            Ok(Expr::Bin("-", Box::new(Expr::Num(0.0)), Box::new(atom)))
        }
        Some(Tok::LParen) => {
            *pos += 1;
            let inner = parse_expr(toks, pos, 0, depth + 1)?;
            match toks.get(*pos) {
                Some(Tok::RParen) => {
                    *pos += 1;
                    Ok(inner)
                }
                _ => Err("thiếu dấu đóng )".into()),
            }
        }
        _ => Err("kỳ vọng số, biến hoặc (".into()),
    }
}

/// Parse công khai (dùng cho test và kiểm tra khi lưu trường).
pub fn parse_formula(input: &str) -> Result<Expr, String> {
    let toks = tokenize(input)?;
    if toks.is_empty() {
        return Err("biểu thức rỗng".into());
    }
    let mut pos = 0;
    let e = parse_expr(&toks, &mut pos, 0, 0)?;
    if pos != toks.len() {
        return Err("có phần thừa sau biểu thức".into());
    }
    Ok(e)
}

// ---------- đánh giá ----------

/// Ngữ cảnh đánh giá: giá trị các trường của bản ghi hiện tại.
pub struct EvalCtx {
    pub vars: HashMap<String, f64>,
}

/// Ép giá trị JSON sang số để tính; null / chuỗi không số → 0.
pub fn as_number(v: &Value) -> f64 {
    match v {
        Value::Number(n) => n.as_f64().unwrap_or(0.0),
        Value::Bool(b) => {
            if *b {
                1.0
            } else {
                0.0
            }
        }
        Value::String(s) => s.parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

/// Đánh giá AST trong ngữ cảnh; trả về f64.
pub fn eval_expr(e: &Expr, ctx: &EvalCtx) -> Result<f64, String> {
    match e {
        Expr::Num(n) => Ok(*n),
        Expr::Var(name) => ctx
            .vars
            .get(name)
            .copied()
            .ok_or_else(|| format!("trường {name} không có trong bản ghi")),
        Expr::Bin(op, l, r) => {
            let lv = eval_expr(l, ctx)?;
            let rv = eval_expr(r, ctx)?;
            match *op {
                "+" => Ok(lv + rv),
                "-" => Ok(lv - rv),
                "*" => Ok(lv * rv),
                "/" => {
                    if rv == 0.0 {
                        Err("chia cho 0".into())
                    } else {
                        Ok(lv / rv)
                    }
                }
                "%" => {
                    if rv == 0.0 {
                        Err("chia lấy dư cho 0".into())
                    } else {
                        Ok(lv % rv)
                    }
                }
                "<" => Ok(if lv < rv { 1.0 } else { 0.0 }),
                ">" => Ok(if lv > rv { 1.0 } else { 0.0 }),
                "<=" => Ok(if lv <= rv { 1.0 } else { 0.0 }),
                ">=" => Ok(if lv >= rv { 1.0 } else { 0.0 }),
                "==" => Ok(if lv == rv { 1.0 } else { 0.0 }),
                "!=" => Ok(if lv != rv { 1.0 } else { 0.0 }),
                other => Err(format!("toán tử lạ: {other}")),
            }
        }
    }
}

/// Tính giá trị formula cho một bản ghi: đọc biến từ data của bản ghi.
pub fn compute_formula(
    expr: &Expr,
    record_data: &serde_json::Map<String, Value>,
    schema: &TableSchema,
) -> Result<Value, String> {
    let mut vars = HashMap::new();
    for f in &schema.fields {
        if let Some(v) = record_data.get(&f.key) {
            if !crate::fields::COMPUTED_TYPES.contains(&f.field_type.as_str()) {
                vars.insert(f.key.clone(), as_number(v));
            }
        }
    }
    let ctx = EvalCtx { vars };
    let out = eval_expr(expr, &ctx)?;
    if out.fract() == 0.0 && out.abs() < 1e15 {
        Ok(Value::from(out as i64))
    } else {
        // Làm tròn tới 10 chữ số lẻ để tránh nhiễu dấu phẩy động.
        Ok(serde_json::Number::from_f64((out * 1e10).round() / 1e10)
            .map(Value::Number)
            .unwrap_or(Value::Null))
    }
}

// ---------- lookup và rollup ----------

#[allow(dead_code)] // lookup/rollup sẽ được nối vào pipeline tính lại ở G3 UI (grid).
pub fn compute_lookup(
    link_values: &[Value],
    target_field: &str,
    targets: &HashMap<String, serde_json::Map<String, Value>>,
) -> Value {
    let out: Vec<Value> = link_values
        .iter()
        .filter_map(|id| id.as_str())
        .filter_map(|id| targets.get(id))
        .filter_map(|data| data.get(target_field).cloned())
        .collect();
    Value::Array(out)
}

#[allow(dead_code)] // xem ghi chú trên compute_lookup.
pub fn rollup_aggregate(agg: &str, values: &[f64]) -> Result<Value, String> {
    let non_empty = !values.is_empty();
    match agg {
        "count" => Ok(Value::from(values.len() as i64)),
        "sum" => {
            let s: f64 = values.iter().sum();
            Ok(number_value(s))
        }
        "avg" => {
            if !non_empty {
                return Ok(Value::Null);
            }
            let s: f64 = values.iter().sum();
            Ok(number_value(s / values.len() as f64))
        }
        "min" => values
            .iter()
            .copied()
            .fold(None::<f64>, |acc, x| Some(acc.map_or(x, |a: f64| a.min(x))))
            .map(number_value)
            .ok_or_else(|| "không có giá trị để tính min".into()),
        "max" => values
            .iter()
            .copied()
            .fold(None::<f64>, |acc, x| Some(acc.map_or(x, |a: f64| a.max(x))))
            .map(number_value)
            .ok_or_else(|| "không có giá trị để tính max".into()),
        other => Err(format!("aggregate không hỗ trợ: {other}")),
    }
}

#[allow(dead_code)]
fn number_value(f: f64) -> Value {
    if f.fract() == 0.0 && f.abs() < 1e15 {
        Value::from(f as i64)
    } else {
        serde_json::Number::from_f64((f * 1e10).round() / 1e10)
            .map(Value::Number)
            .unwrap_or(Value::Null)
    }
}

#[allow(dead_code)] // xem ghi chú trên compute_lookup.
pub fn computed_fields(schema: &TableSchema) -> Vec<&FieldRow> {
    schema
        .fields
        .iter()
        .filter(|f| crate::fields::COMPUTED_TYPES.contains(&f.field_type.as_str()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(src: &str, vars: &[(&str, f64)]) -> f64 {
        let e = parse_formula(src).expect("parse được");
        let ctx = EvalCtx {
            vars: vars.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
        };
        eval_expr(&e, &ctx).expect("tính được")
    }

    #[test]
    fn arithmetic_precedence() {
        assert_eq!(eval("1 + 2 * 3", &[]), 7.0);
        assert_eq!(eval("(1 + 2) * 3", &[]), 9.0);
        assert_eq!(eval("10 / 4", &[]), 2.5);
        assert_eq!(eval("10 % 3", &[]), 1.0);
    }

    #[test]
    fn variables_and_comparison() {
        assert_eq!(
            eval("gia_ban * so_luong", &[("gia_ban", 2.5), ("so_luong", 4.0)]),
            10.0
        );
        assert_eq!(eval("a > 5", &[("a", 7.0)]), 1.0);
        assert_eq!(eval("a > 5", &[("a", 3.0)]), 0.0);
        assert_eq!(eval("a <= 5", &[("a", 5.0)]), 1.0);
        assert_eq!(eval("a == 2", &[("a", 2.0)]), 1.0);
        assert_eq!(eval("a != 2", &[("a", 2.0)]), 0.0);
    }

    #[test]
    fn unary_minus_and_nested() {
        assert_eq!(eval("-5 + 3", &[]), -2.0);
        assert_eq!(eval("((2))", &[]), 2.0);
        assert_eq!(eval("2 * (1 + (3 - 1))", &[]), 6.0);
    }

    #[test]
    fn errors_are_rejected() {
        assert!(parse_formula("1 +").is_err());
        assert!(parse_formula("(1 + 2").is_err());
        assert!(parse_formula("1 @ 2").is_err());
        assert!(parse_formula("").is_err());
        let e = parse_formula("biet_khong").unwrap();
        assert!(eval_expr(
            &e,
            &EvalCtx {
                vars: HashMap::new()
            }
        )
        .is_err());
        let div = parse_formula("1 / 0").unwrap();
        assert!(eval_expr(
            &div,
            &EvalCtx {
                vars: HashMap::new()
            }
        )
        .is_err());
    }

    #[test]
    fn deep_expressions_are_capped() {
        // 20 tầng ngoặc vượt giới hạn 16 tầng.
        let deep = "(".repeat(20).to_owned() + &"1".repeat(1) + &")".repeat(20);
        assert!(parse_formula(&deep).is_err());
        // 16 tầng vẫn ổn.
        let ok = "(".repeat(16) + "1" + &")".repeat(16);
        assert!(parse_formula(&ok).is_ok());
    }

    #[test]
    fn rollup_aggregates_fixed_dataset() {
        // Bộ test cố định theo tiêu chí nghiệm thu G3.
        let data = [10.0, 20.0, 30.0, 40.0];
        assert_eq!(rollup_aggregate("sum", &data).unwrap(), Value::from(100));
        assert_eq!(rollup_aggregate("avg", &data).unwrap(), Value::from(25));
        assert_eq!(rollup_aggregate("min", &data).unwrap(), Value::from(10));
        assert_eq!(rollup_aggregate("max", &data).unwrap(), Value::from(40));
        assert_eq!(rollup_aggregate("count", &data).unwrap(), Value::from(4));
        assert!(rollup_aggregate("median", &data).is_err());
        assert_eq!(rollup_aggregate("avg", &[]).unwrap(), Value::Null);
        assert!(rollup_aggregate("min", &[]).is_err());
    }

    #[test]
    fn lookup_collects_linked_values() {
        let mut t1 = serde_json::Map::new();
        t1.insert("gia".into(), Value::from(5));
        let mut t2 = serde_json::Map::new();
        t2.insert("gia".into(), Value::from(7));
        let targets = HashMap::from([("r1".to_string(), t1), ("r2".to_string(), t2)]);
        let links = vec![Value::String("r1".into()), Value::String("r2".into())];
        assert_eq!(
            compute_lookup(&links, "gia", &targets),
            Value::Array(vec![Value::from(5), Value::from(7)])
        );
        // Link tới bản ghi không tồn tại bị bỏ qua.
        let ghost = vec![Value::String("r3".into())];
        assert_eq!(
            compute_lookup(&ghost, "gia", &targets),
            Value::Array(vec![])
        );
    }

    #[test]
    fn as_number_coerces_sensibly() {
        assert_eq!(as_number(&Value::from(3)), 3.0);
        assert_eq!(as_number(&json_num(2.5)), 2.5);
        assert_eq!(as_number(&Value::String("1.5".into())), 1.5);
        assert_eq!(as_number(&Value::String("abc".into())), 0.0);
        assert_eq!(as_number(&Value::Null), 0.0);
        assert_eq!(as_number(&Value::Bool(true)), 1.0);
    }

    fn json_num(f: f64) -> Value {
        serde_json::Number::from_f64(f).map(Value::Number).unwrap()
    }
}
