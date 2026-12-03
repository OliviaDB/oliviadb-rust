// SPDX-License-Identifier: Apache-2.0
//! Segment search arguments, by the rules of IMS 15.5 Application Programming, "SSA coding
//! rules" (page 222): the segment name in 8 bytes padded with blanks; byte 9 a blank when
//! the SSA has nothing else, `*` when command codes follow (the last one followed by a
//! blank, or by the left parenthesis of a qualification); a qualification statement in
//! parentheses, each statement a field name in 8 bytes, a relational operator in 2 bytes
//! (Table 38) and the comparative value, as long as the field in the DBD; statements joined
//! by `*` (dependent AND), `+` (logical OR) or `#` (independent AND).

use crate::{Error, Result};

/// An SSA under construction. Names, command codes and operators are ASCII: the SSA is for
/// a program scheduled with an ASCII runtime. Values are the program's bytes, passed as
/// they are.
///
/// ```
/// use oliviadb_dli::Ssa;
/// assert_eq!(Ssa::new("CUST").build().unwrap(), b"CUST     ");
/// assert_eq!(Ssa::new("CUST").command_codes("D").build().unwrap(), b"CUST    *D ");
/// assert_eq!(
///     Ssa::new("CUST").qual("CUSTNO", "=", b"C00002").or("CUSTNO", ">=", b"C00009").build().unwrap(),
///     b"CUST    (CUSTNO   =C00002+CUSTNO  >=C00009)",
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ssa {
    segment: String,
    codes: String,
    quals: Vec<(u8, String, String, Vec<u8>)>,
}

impl Ssa {
    /// An SSA on segment type `segment` (1 to 8 characters).
    pub fn new(segment: &str) -> Ssa {
        Ssa { segment: segment.to_string(), codes: String::new(), quals: Vec::new() }
    }

    /// Command codes (`D`, `F`, `L`, `N`, `P`, `U`, `V`, `-`, `C`, `Q` with its class
    /// letter, ...), written after the `*`.
    pub fn command_codes(mut self, codes: &str) -> Ssa {
        self.codes.push_str(codes);
        self
    }

    /// The first qualification statement: field, relational operator, value.
    pub fn qual(self, field: &str, op: &str, value: &[u8]) -> Ssa {
        self.push(0, field, op, value)
    }

    /// A further statement joined by a dependent AND (`*`).
    pub fn and(self, field: &str, op: &str, value: &[u8]) -> Ssa {
        self.push(b'*', field, op, value)
    }

    /// A further statement joined by a logical OR (`+`).
    pub fn or(self, field: &str, op: &str, value: &[u8]) -> Ssa {
        self.push(b'+', field, op, value)
    }

    /// A further statement joined by an independent AND (`#`).
    pub fn independent_and(self, field: &str, op: &str, value: &[u8]) -> Ssa {
        self.push(b'#', field, op, value)
    }

    fn push(mut self, join: u8, field: &str, op: &str, value: &[u8]) -> Ssa {
        self.quals.push((join, field.to_string(), op.to_string(), value.to_vec()));
        self
    }

    /// The SSA's bytes.
    pub fn build(&self) -> Result<Vec<u8>> {
        let mut out = name8(&self.segment, "segment name")?;
        if !self.codes.is_empty() {
            if !self.codes.bytes().all(|c| c.is_ascii_uppercase() || c == b'-') {
                return Err(Error::Argument(format!("command codes {:?}: letters A-Z and -", self.codes)));
            }
            out.push(b'*');
            out.extend_from_slice(self.codes.as_bytes());
        }
        if self.quals.is_empty() {
            out.push(b' ');
            return Ok(out);
        }
        out.push(b'(');
        for (i, (join, field, op, value)) in self.quals.iter().enumerate() {
            match (i, *join) {
                (0, 0) => {}
                (0, _) => return Err(Error::Argument("the first qualification statement comes from qual".into())),
                (_, 0) => return Err(Error::Argument("a further qualification statement takes and, or or independent_and".into())),
                (_, j) => out.push(j),
            }
            out.extend_from_slice(&name8(field, "field name")?);
            out.extend_from_slice(&operator(op)?);
            out.extend_from_slice(value);
        }
        out.push(b')');
        Ok(out)
    }
}

fn name8(name: &str, what: &str) -> Result<Vec<u8>> {
    let b = name.as_bytes();
    if b.is_empty() || b.len() > 8 || !b.iter().all(|c| c.is_ascii_alphanumeric() || b"@#$".contains(c)) {
        return Err(Error::Argument(format!("{what} {name:?}: 1 to 8 letters, digits, @, # or $")));
    }
    let mut v = b.to_vec();
    v.resize(8, b' ');
    Ok(v)
}

/// The 2-byte relational operator (Table 38): `=`, `>=`, `=>`, `<=`, `=<`, `>`, `<`, `¬=`,
/// `=¬` and the alphabetic `EQ`, `GE`, `LE`, `GT`, `LT`, `NE`. A one-character operator is
/// preceded by a blank, as the manual's assembler example codes `CL2' ='`. The not sign is
/// written as its ISO-8859-1 byte X'AC'.
fn operator(op: &str) -> Result<[u8; 2]> {
    Ok(match op {
        "=" => *b" =",
        ">" => *b" >",
        "<" => *b" <",
        ">=" | "=>" | "<=" | "=<" | "EQ" | "GE" | "LE" | "GT" | "LT" | "NE" => {
            let b = op.as_bytes();
            [b[0], b[1]]
        }
        "¬=" => [0xAC, b'='],
        "=¬" => [b'=', 0xAC],
        _ => return Err(Error::Argument(format!("relational operator {op:?} is not one of Table 38"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn forms() {
        assert_eq!(Ssa::new("PART").build().unwrap(), b"PART     ");
        assert_eq!(Ssa::new("PART").command_codes("DP").qual("PARTNO", "GE", b"P1").build().unwrap(), b"PART    *DP(PARTNO  GEP1)");
        assert_eq!(
            Ssa::new("A").qual("F", "<", b"1").and("G", "¬=", b"2").independent_and("H", "=<", b"3").build().unwrap(),
            b"A       (F        <1*G       \xAC=2#H       =<3)"
        );
    }

    #[test]
    fn refused() {
        assert!(Ssa::new("TOOLONGNAME").build().is_err());
        assert!(Ssa::new("").build().is_err());
        assert!(Ssa::new("A").qual("F", "==", b"1").build().is_err());
        assert!(Ssa::new("A").command_codes("d").build().is_err());
        assert!(Ssa::new("A").and("F", "=", b"1").build().is_err());
    }
}
