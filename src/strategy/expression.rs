use crate::controller::events::ObservationCondition;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ValueType {
    Boolean,
    Number,
    String,
    Timestamp,
    Duration,
}

impl ValueType {
    pub fn accepts(self, value: &Value) -> bool {
        match self {
            Self::Boolean => value.is_boolean(),
            Self::String => value.is_string(),
            Self::Number => value.is_number(),
            Self::Timestamp | Self::Duration => value
                .as_f64()
                .is_some_and(|v| v.fract() == 0. && (0.0..=9_007_199_254_740_991.).contains(&v)),
        }
    }

    fn numeric(self) -> bool {
        !matches!(self, Self::String | Self::Boolean)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Operator {
    And,
    Or,
    Not,
    Known,
    Equal,
    Greater,
    Less,
    Contains,
    Add,
    Subtract,
    Multiply,
    Divide,
    Modulo,
    Ceil,
    Countdown,
    Remaining,
}

impl Operator {
    pub fn arity(self) -> usize {
        match self {
            Self::Not | Self::Known | Self::Ceil | Self::Countdown => 1,
            _ => 2,
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Expr {
    Literal { value: Value },
    Read { source: String },
    Apply { op: Operator, args: Vec<Expr> },
}

pub(crate) type Types = BTreeMap<String, ValueType>;
pub(crate) type Values = BTreeMap<String, Value>;

pub(crate) fn sources(strategy: &super::Declaration) -> Types {
    use ValueType::*;
    let mut types = Types::from([("now".into(), Timestamp)]);
    for var in &strategy.variables {
        types.insert(format!("var.{}", var.name), var.ty);
    }
    for (name, condition) in &strategy.observations {
        let prefix = format!("obs.{name}");
        types.insert(format!("{prefix}.capturedAt"), Timestamp);
        types.insert(format!("{prefix}.status"), String);
        types.insert(format!("{prefix}.valid"), Boolean);
        let (field, ty) = match condition {
            ObservationCondition::Ui(_) => ("matched", Boolean),
            ObservationCondition::Text(_) => ("text", String),
        };
        types.insert(format!("{prefix}.{field}"), ty);
    }
    types
}

impl Expr {
    pub fn check(&self, scope: &Types, expected: ValueType) -> Result<(), String> {
        let ty = self.infer(scope)?;
        if ty == expected || (ty == ValueType::Number && expected.numeric()) {
            Ok(())
        } else {
            Err(format!("Expected {expected:?}, got {ty:?}"))
        }
    }

    pub fn infer(&self, scope: &Types) -> Result<ValueType, String> {
        use Operator::*;
        use ValueType::*;
        let (op, args) = match self {
            Self::Read { source } => {
                return scope
                    .get(source)
                    .copied()
                    .ok_or_else(|| format!("Unknown or unavailable input '{source}'"));
            }
            Self::Literal { value } => {
                return match value {
                    Value::Bool(_) => Ok(Boolean),
                    Value::Number(_) => Ok(Number),
                    Value::String(_) => Ok(String),
                    _ => Err("Expected a string, number or boolean literal".into()),
                };
            }
            Self::Apply { op, args } => (op, args),
        };
        if args.len() != op.arity() {
            return Err(format!("{op:?} requires {} inputs", op.arity()));
        }
        let left = args[0].infer(scope)?;
        let right = if args.len() == 2 {
            args[1].infer(scope)?
        } else {
            left
        };
        let numeric = left.numeric() && right.numeric();
        match op {
            Known => Ok(Boolean),
            And | Or | Not if left == Boolean && right == Boolean => Ok(Boolean),
            Contains if left == String && right == String => Ok(Boolean),
            Equal if left == right || numeric => Ok(Boolean),
            Greater | Less if numeric => Ok(Boolean),
            Countdown if left == String => Ok(Duration),
            Remaining
                if matches!(left, Timestamp | Number) && matches!(right, Duration | Number) =>
            {
                Ok(Duration)
            }
            Add | Subtract if numeric && left == Timestamp && right != Timestamp => Ok(Timestamp),
            Subtract if left == Timestamp && right == Timestamp => Ok(Duration),
            Add | Subtract | Multiply | Divide | Modulo | Ceil if numeric => Ok(Number),
            _ => Err(format!("Invalid operands for {op:?}: {left:?}, {right:?}")),
        }
    }
}

pub(crate) struct Context<'a> {
    pub state: &'a Values,
    pub outputs: &'a Values,
    pub now: u64,
}

impl Context<'_> {
    pub fn eval(&self, expr: &Expr) -> Result<Value, String> {
        use Operator::*;
        let (op, args) = match expr {
            Expr::Literal { value } => return Ok(value.clone()),
            Expr::Read { source } if source == "now" => return Ok(self.now.into()),
            Expr::Read { source } => {
                return Ok(self
                    .state
                    .get(source)
                    .or_else(|| self.outputs.get(source))
                    .cloned()
                    .unwrap_or(Value::Null));
            }
            Expr::Apply { op, args } => (op, args),
        };
        let a = self.eval(&args[0])?;
        match op {
            Known => return Ok((!a.is_null()).into()),
            And if a == false => return Ok(false.into()),
            Or if a == true => return Ok(true.into()),
            _ => {}
        }
        let b = if args.len() == 2 {
            self.eval(&args[1])?
        } else {
            Value::Null
        };
        match op {
            And if b == false => return Ok(false.into()),
            Or if b == true => return Ok(true.into()),
            _ if a.is_null() || (args.len() == 2 && b.is_null()) => return Ok(Value::Null),
            And | Or => return Ok(b),
            Not => return Ok((a == false).into()),
            Contains => return Ok(a.as_str().unwrap().contains(b.as_str().unwrap()).into()),
            Countdown => return Ok(parse_countdown(a.as_str().unwrap()).into()),
            Equal if !a.is_number() => return Ok((a == b).into()),
            _ => {}
        }
        let x = a.as_f64().ok_or("Expected numeric value")?;
        let y = b.as_f64().unwrap_or_default();
        let n = match op {
            Equal => return Ok((x == y).into()),
            Less => return Ok((x < y).into()),
            Greater => return Ok((x > y).into()),
            Add => x + y,
            Subtract => x - y,
            Multiply => x * y,
            Divide => x / y,
            Modulo => x.rem_euclid(y),
            Ceil => x.ceil(),
            Remaining if y > 0. => {
                let delta = x - self.now as f64;
                if delta > 0. {
                    delta
                } else {
                    y - (-delta).rem_euclid(y)
                }
            }
            Remaining => return Err("Wave period must be positive".into()),
            _ => return Err("Invalid operator".into()),
        };
        if !n.is_finite() {
            return Err("Invalid arithmetic result".into());
        }
        Ok(if n.fract() == 0. && n.abs() <= 9_007_199_254_740_991. {
            json!(n as i64)
        } else {
            json!(n)
        })
    }
}

fn parse_countdown(text: &str) -> Option<u64> {
    let text = text.trim().trim_end_matches(['s', '秒']).trim();
    let seconds = match text.split_once([':', '：']) {
        Some((m, s)) => {
            let seconds = s.trim().parse::<u64>().ok()?;
            if seconds >= 60 {
                return None;
            }
            m.trim()
                .parse::<u64>()
                .ok()?
                .checked_mul(60)?
                .checked_add(seconds)?
        }
        None => text.parse::<u64>().ok()?,
    };
    seconds
        .checked_mul(1000)
        .filter(|ms| *ms <= 9_007_199_254_740_991)
}
