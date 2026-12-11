//! Recursive-descent SQL parser.

use super::ast::*;
use super::lexer::{lex, Tok};
use crate::value::Value;

pub fn parse(src: &str) -> Result<Vec<Stmt>, String> {
    let toks = lex(src)?;
    let mut p = Parser {
        toks,
        pos: 0,
        src_len: src.len(),
        nesting: 0,
        operators: 0,
    };
    let mut out = Vec::new();
    loop {
        while p.eat_sym(";") {}
        if p.at_end() {
            break;
        }
        out.push(p.statement()?);
        if !p.at_end() && !p.eat_sym(";") {
            return Err(p.error("expected ';' or end of input"));
        }
    }
    Ok(out)
}

/// Words that cannot be used as bare table aliases.
const RESERVED: &[&str] = &[
    "select",
    "from",
    "where",
    "group",
    "having",
    "order",
    "limit",
    "offset",
    "join",
    "inner",
    "cross",
    "on",
    "and",
    "or",
    "not",
    "as",
    "by",
    "asc",
    "desc",
    "is",
    "in",
    "between",
    "like",
    "null",
    "values",
    "set",
    "union",
    "left",
    "right",
    "full",
    "outer",
    "natural",
    "using",
    "except",
    "intersect",
];

/// Deepest nesting of parentheses, and most operators in one expression.
/// Past these the parser gives up instead of overflowing the stack later.
const MAX_NESTING: usize = 100;
const MAX_OPERATORS: usize = 1000;

struct Parser {
    toks: Vec<(Tok, usize)>,
    pos: usize,
    src_len: usize,
    nesting: usize,
    operators: usize,
}

impl Parser {
    fn at_end(&self) -> bool {
        self.pos >= self.toks.len()
    }

    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos).map(|t| &t.0)
    }

    fn error(&self, msg: &str) -> String {
        let at = self.toks.get(self.pos).map_or(self.src_len, |t| t.1);
        match self.peek() {
            Some(t) => format!("{msg}, found {} at offset {at}", describe(t)),
            None => format!("{msg}, found end of input"),
        }
    }

    fn is_kw(&self, kw: &str) -> bool {
        matches!(self.peek(), Some(Tok::Word(w)) if w.eq_ignore_ascii_case(kw))
    }

    fn is_kw_at(&self, offset: usize, kw: &str) -> bool {
        matches!(self.toks.get(self.pos + offset), Some((Tok::Word(w), _)) if w.eq_ignore_ascii_case(kw))
    }

    fn eat_kw(&mut self, kw: &str) -> bool {
        if self.is_kw(kw) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_kw(&mut self, kw: &str) -> Result<(), String> {
        if self.eat_kw(kw) {
            Ok(())
        } else {
            Err(self.error(&format!("expected {}", kw.to_uppercase())))
        }
    }

    fn eat_sym(&mut self, s: &str) -> bool {
        if matches!(self.peek(), Some(Tok::Sym(x)) if *x == s) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn expect_sym(&mut self, s: &str) -> Result<(), String> {
        if self.eat_sym(s) {
            Ok(())
        } else {
            Err(self.error(&format!("expected '{s}'")))
        }
    }

    fn ident(&mut self) -> Result<String, String> {
        match self.peek() {
            Some(Tok::Word(w)) if !RESERVED.contains(&w.to_ascii_lowercase().as_str()) => {
                let w = w.to_ascii_lowercase();
                self.pos += 1;
                Ok(w)
            }
            Some(Tok::Quoted(w)) => {
                let w = w.clone();
                self.pos += 1;
                Ok(w)
            }
            _ => Err(self.error("expected a name")),
        }
    }

    fn statement(&mut self) -> Result<Stmt, String> {
        if self.eat_kw("explain") {
            let inner = self.statement()?;
            return match inner {
                Stmt::Select(_) | Stmt::Update { .. } | Stmt::Delete { .. } => Ok(Stmt::Explain(Box::new(inner))),
                _ => Err("EXPLAIN works with SELECT, UPDATE and DELETE".into()),
            };
        }
        if self.eat_kw("select") {
            return Ok(Stmt::Select(Box::new(self.select_body()?)));
        }
        if self.eat_kw("insert") {
            return self.insert();
        }
        if self.eat_kw("update") {
            let table = self.ident()?;
            self.expect_kw("set")?;
            let mut sets = Vec::new();
            loop {
                let col = self.ident()?;
                self.expect_sym("=")?;
                sets.push((col, self.expr()?));
                if !self.eat_sym(",") {
                    break;
                }
            }
            let filter = if self.eat_kw("where") { Some(self.expr()?) } else { None };
            return Ok(Stmt::Update { table, sets, filter });
        }
        if self.eat_kw("delete") {
            self.expect_kw("from")?;
            let table = self.ident()?;
            let filter = if self.eat_kw("where") { Some(self.expr()?) } else { None };
            return Ok(Stmt::Delete { table, filter });
        }
        if self.eat_kw("create") {
            return self.create();
        }
        if self.eat_kw("begin") {
            self.eat_kw("transaction");
            return Ok(Stmt::Begin);
        }
        if self.eat_kw("commit") || self.eat_kw("end") {
            self.eat_kw("transaction");
            return Ok(Stmt::Commit);
        }
        if self.eat_kw("rollback") {
            self.eat_kw("transaction");
            return Ok(Stmt::Rollback);
        }
        Err(self.error("expected a statement"))
    }

    fn if_not_exists(&mut self) -> Result<bool, String> {
        if self.eat_kw("if") {
            self.expect_kw("not")?;
            self.expect_kw("exists")?;
            return Ok(true);
        }
        Ok(false)
    }

    fn create(&mut self) -> Result<Stmt, String> {
        if self.eat_kw("index") {
            let if_not_exists = self.if_not_exists()?;
            let name = self.ident()?;
            self.expect_kw("on")?;
            let table = self.ident()?;
            self.expect_sym("(")?;
            let column = self.ident()?;
            if self.eat_sym(",") {
                return Err("indexes on more than one column are not supported".into());
            }
            self.expect_sym(")")?;
            return Ok(Stmt::CreateIndex {
                name,
                table,
                column,
                if_not_exists,
            });
        }
        self.expect_kw("table")?;
        let if_not_exists = self.if_not_exists()?;
        let name = self.ident()?;
        self.expect_sym("(")?;
        let mut columns = Vec::new();
        loop {
            let col = self.ident()?;
            let ty = if self.eat_kw("integer") || self.eat_kw("int") {
                Type::Integer
            } else if self.eat_kw("text") || self.eat_kw("varchar") {
                if self.eat_sym("(") {
                    // VARCHAR(n): the length is accepted and ignored, as in SQLite.
                    match self.peek() {
                        Some(Tok::Int(_)) => self.pos += 1,
                        _ => return Err(self.error("expected a length")),
                    }
                    self.expect_sym(")")?;
                }
                Type::Text
            } else {
                return Err(self.error("expected a column type (INTEGER or TEXT)"));
            };
            let mut def = ColumnDef {
                name: col,
                ty,
                primary_key: false,
                not_null: false,
            };
            loop {
                if self.eat_kw("primary") {
                    self.expect_kw("key")?;
                    def.primary_key = true;
                } else if self.eat_kw("not") {
                    self.expect_kw("null")?;
                    def.not_null = true;
                } else {
                    break;
                }
            }
            columns.push(def);
            if !self.eat_sym(",") {
                break;
            }
        }
        self.expect_sym(")")?;
        Ok(Stmt::CreateTable {
            name,
            columns,
            if_not_exists,
        })
    }

    fn insert(&mut self) -> Result<Stmt, String> {
        self.expect_kw("into")?;
        let table = self.ident()?;
        let columns = if self.eat_sym("(") {
            let mut cols = vec![self.ident()?];
            while self.eat_sym(",") {
                cols.push(self.ident()?);
            }
            self.expect_sym(")")?;
            Some(cols)
        } else {
            None
        };
        self.expect_kw("values")?;
        let mut rows = Vec::new();
        loop {
            self.expect_sym("(")?;
            let mut row = vec![self.expr()?];
            while self.eat_sym(",") {
                row.push(self.expr()?);
            }
            self.expect_sym(")")?;
            rows.push(row);
            if !self.eat_sym(",") {
                break;
            }
        }
        Ok(Stmt::Insert { table, columns, rows })
    }

    fn table_ref(&mut self) -> Result<TableRef, String> {
        let name = self.ident()?;
        let bare =
            |p: &Self| matches!(p.peek(), Some(Tok::Word(w)) if !RESERVED.contains(&w.to_ascii_lowercase().as_str()));
        let alias = if self.eat_kw("as") || bare(self) {
            self.ident()?
        } else {
            name.clone()
        };
        Ok(TableRef { name, alias })
    }

    fn select_body(&mut self) -> Result<Select, String> {
        let distinct = self.eat_kw("distinct");
        if !distinct {
            self.eat_kw("all");
        }
        let mut items = Vec::new();
        loop {
            if self.eat_sym("*") {
                items.push(SelectItem::Star);
            } else if matches!(self.peek(), Some(Tok::Word(_)))
                && matches!(self.toks.get(self.pos + 1), Some((Tok::Sym("."), _)))
                && matches!(self.toks.get(self.pos + 2), Some((Tok::Sym("*"), _)))
            {
                let t = self.ident()?;
                self.pos += 2;
                items.push(SelectItem::TableStar(t));
            } else {
                let expr = self.expr()?;
                let bare =
                    matches!(self.peek(), Some(Tok::Word(w)) if !RESERVED.contains(&w.to_ascii_lowercase().as_str()));
                let alias = if self.eat_kw("as") || bare {
                    Some(self.ident()?)
                } else {
                    None
                };
                items.push(SelectItem::Expr { expr, alias });
            }
            if !self.eat_sym(",") {
                break;
            }
        }

        let mut from = Vec::new();
        let mut conds: Vec<Expr> = Vec::new();
        if self.eat_kw("from") {
            from.push(self.table_ref()?);
            loop {
                if self.eat_sym(",") {
                    from.push(self.table_ref()?);
                } else if self.is_kw("join") || (self.is_kw("inner") && self.is_kw_at(1, "join")) {
                    self.eat_kw("inner");
                    self.expect_kw("join")?;
                    from.push(self.table_ref()?);
                    if self.eat_kw("on") {
                        conds.push(self.expr()?);
                    }
                } else if self.is_kw("cross") && self.is_kw_at(1, "join") {
                    self.pos += 2;
                    from.push(self.table_ref()?);
                } else if ["left", "right", "full", "natural"].iter().any(|k| self.is_kw(k)) {
                    return Err("only inner joins are supported (no LEFT, RIGHT, FULL or NATURAL)".into());
                } else {
                    break;
                }
            }
        }
        if self.eat_kw("where") {
            conds.push(self.expr()?);
        }
        let filter = conds.into_iter().reduce(|a, b| Expr::bin(BinOp::And, a, b));

        let mut group_by = Vec::new();
        if self.eat_kw("group") {
            self.expect_kw("by")?;
            group_by.push(self.expr()?);
            while self.eat_sym(",") {
                group_by.push(self.expr()?);
            }
        }
        let having = if self.eat_kw("having") {
            Some(self.expr()?)
        } else {
            None
        };
        let mut order_by = Vec::new();
        if self.eat_kw("order") {
            self.expect_kw("by")?;
            loop {
                let expr = self.expr()?;
                let desc = if self.eat_kw("desc") {
                    true
                } else {
                    self.eat_kw("asc");
                    false
                };
                order_by.push(OrderTerm { expr, desc });
                if !self.eat_sym(",") {
                    break;
                }
            }
        }
        let mut limit = None;
        let mut offset = None;
        if self.eat_kw("limit") {
            limit = Some(self.expr()?);
            if self.eat_kw("offset") {
                offset = Some(self.expr()?);
            } else if self.eat_sym(",") {
                // LIMIT a, b means OFFSET a LIMIT b
                offset = limit.take();
                limit = Some(self.expr()?);
            }
        }
        Ok(Select {
            distinct,
            items,
            from,
            filter,
            group_by,
            having,
            order_by,
            limit,
            offset,
        })
    }

    // -- expressions, lowest precedence first --------------------------------

    pub fn expr(&mut self) -> Result<Expr, String> {
        if self.nesting == 0 {
            self.operators = 0;
        }
        if self.nesting >= MAX_NESTING {
            return Err("expression nested too deeply".into());
        }
        self.nesting += 1;
        let r = self.or();
        self.nesting -= 1;
        r
    }

    /// Count one operator node; long chains make deep trees just like nesting.
    fn op(&mut self) -> Result<(), String> {
        self.operators += 1;
        if self.operators > MAX_OPERATORS {
            return Err(format!("expression too large (more than {MAX_OPERATORS} operators)"));
        }
        Ok(())
    }

    fn or(&mut self) -> Result<Expr, String> {
        let mut l = self.and()?;
        while self.eat_kw("or") {
            self.op()?;
            l = Expr::bin(BinOp::Or, l, self.and()?);
        }
        Ok(l)
    }

    fn and(&mut self) -> Result<Expr, String> {
        let mut l = self.not()?;
        while self.eat_kw("and") {
            self.op()?;
            l = Expr::bin(BinOp::And, l, self.not()?);
        }
        Ok(l)
    }

    fn not(&mut self) -> Result<Expr, String> {
        if self.eat_kw("not") {
            self.op()?;
            return Ok(Expr::Not(Box::new(self.not()?)));
        }
        self.comparison()
    }

    /// `=`, `<>`, IS, IN, LIKE and BETWEEN. As in SQLite, these bind more
    /// loosely than `<`, `<=`, `>`, `>=`, so `2 = 1 < 3` is `2 = (1 < 3)`.
    fn comparison(&mut self) -> Result<Expr, String> {
        let mut l = self.relational()?;
        loop {
            self.op()?;
            let op = match self.peek() {
                Some(Tok::Sym("=" | "==")) => BinOp::Eq,
                Some(Tok::Sym("!=" | "<>")) => BinOp::Ne,
                _ => {
                    if self.eat_kw("is") {
                        let negated = self.eat_kw("not");
                        self.expect_kw("null")?;
                        l = Expr::IsNull {
                            expr: Box::new(l),
                            negated,
                        };
                        continue;
                    }
                    let negated = self.is_kw("not")
                        && (self.is_kw_at(1, "in") || self.is_kw_at(1, "between") || self.is_kw_at(1, "like"));
                    if negated {
                        self.pos += 1;
                    }
                    if self.eat_kw("in") {
                        self.expect_sym("(")?;
                        let mut list = vec![self.expr()?];
                        while self.eat_sym(",") {
                            list.push(self.expr()?);
                        }
                        self.expect_sym(")")?;
                        l = Expr::InList {
                            expr: Box::new(l),
                            list,
                            negated,
                        };
                        continue;
                    }
                    if self.eat_kw("between") {
                        let lo = self.relational()?;
                        self.expect_kw("and")?;
                        let hi = self.relational()?;
                        l = Expr::Between {
                            expr: Box::new(l),
                            lo: Box::new(lo),
                            hi: Box::new(hi),
                            negated,
                        };
                        continue;
                    }
                    if self.eat_kw("like") {
                        let pattern = self.relational()?;
                        l = Expr::Like {
                            expr: Box::new(l),
                            pattern: Box::new(pattern),
                            negated,
                        };
                        continue;
                    }
                    if self.eat_kw("isnull") {
                        l = Expr::IsNull {
                            expr: Box::new(l),
                            negated: false,
                        };
                        continue;
                    }
                    if self.eat_kw("notnull") {
                        l = Expr::IsNull {
                            expr: Box::new(l),
                            negated: true,
                        };
                        continue;
                    }
                    self.operators -= 1;
                    return Ok(l);
                }
            };
            self.pos += 1;
            l = Expr::bin(op, l, self.relational()?);
        }
    }

    fn relational(&mut self) -> Result<Expr, String> {
        let mut l = self.additive()?;
        loop {
            let op = match self.peek() {
                Some(Tok::Sym("<")) => BinOp::Lt,
                Some(Tok::Sym("<=")) => BinOp::Le,
                Some(Tok::Sym(">")) => BinOp::Gt,
                Some(Tok::Sym(">=")) => BinOp::Ge,
                _ => return Ok(l),
            };
            self.op()?;
            self.pos += 1;
            l = Expr::bin(op, l, self.additive()?);
        }
    }

    fn additive(&mut self) -> Result<Expr, String> {
        let mut l = self.multiplicative()?;
        loop {
            let op = if self.eat_sym("+") {
                BinOp::Add
            } else if self.eat_sym("-") {
                BinOp::Sub
            } else {
                return Ok(l);
            };
            self.op()?;
            l = Expr::bin(op, l, self.multiplicative()?);
        }
    }

    fn multiplicative(&mut self) -> Result<Expr, String> {
        let mut l = self.concat()?;
        loop {
            let op = if self.eat_sym("*") {
                BinOp::Mul
            } else if self.eat_sym("/") {
                BinOp::Div
            } else if self.eat_sym("%") {
                BinOp::Rem
            } else {
                return Ok(l);
            };
            self.op()?;
            l = Expr::bin(op, l, self.concat()?);
        }
    }

    fn concat(&mut self) -> Result<Expr, String> {
        let mut l = self.unary()?;
        while self.eat_sym("||") {
            self.op()?;
            l = Expr::bin(BinOp::Concat, l, self.unary()?);
        }
        Ok(l)
    }

    fn unary(&mut self) -> Result<Expr, String> {
        if self.eat_sym("-") {
            self.op()?;
            // Fold negative literals so -9223372036854775808 style values stay ints.
            return Ok(match self.unary()? {
                Expr::Lit(Value::Int(n)) if n != i64::MIN => Expr::Lit(Value::Int(-n)),
                e => Expr::Neg(Box::new(e)),
            });
        }
        if self.eat_sym("+") {
            self.op()?;
            return self.unary();
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<Expr, String> {
        let tok = self
            .peek()
            .cloned()
            .ok_or_else(|| self.error("expected an expression"))?;
        match tok {
            Tok::Int(n) => {
                self.pos += 1;
                Ok(Expr::Lit(Value::Int(n)))
            }
            Tok::Str(s) => {
                self.pos += 1;
                Ok(Expr::Lit(Value::Text(s)))
            }
            Tok::Sym("(") => {
                self.pos += 1;
                let e = self.expr()?;
                self.expect_sym(")")?;
                Ok(e)
            }
            Tok::Word(w) if w.eq_ignore_ascii_case("null") => {
                self.pos += 1;
                Ok(Expr::Lit(Value::Null))
            }
            Tok::Word(w) if matches!(self.toks.get(self.pos + 1), Some((Tok::Sym("("), _))) => {
                self.pos += 2;
                self.call(w.to_ascii_lowercase())
            }
            Tok::Word(w) if RESERVED.contains(&w.to_ascii_lowercase().as_str()) => {
                Err(self.error("expected an expression"))
            }
            Tok::Word(_) | Tok::Quoted(_) => {
                let first = self.ident()?;
                if self.eat_sym(".") {
                    let name = self.ident()?;
                    Ok(Expr::Column {
                        table: Some(first),
                        name,
                    })
                } else {
                    Ok(Expr::Column {
                        table: None,
                        name: first,
                    })
                }
            }
            _ => Err(self.error("expected an expression")),
        }
    }

    fn call(&mut self, name: String) -> Result<Expr, String> {
        let agg = match name.as_str() {
            "count" => Some(AggFunc::Count),
            "sum" => Some(AggFunc::Sum),
            "min" => Some(AggFunc::Min),
            "max" => Some(AggFunc::Max),
            _ => None,
        };
        if let Some(func) = agg {
            if func == AggFunc::Count && self.eat_sym("*") {
                self.expect_sym(")")?;
                return Ok(Expr::Agg {
                    func,
                    arg: None,
                    distinct: false,
                });
            }
            let distinct = self.eat_kw("distinct");
            let arg = self.expr()?;
            if self.eat_sym(",") {
                // min(a, b) / max(a, b) with several arguments are scalar functions in SQLite.
                if matches!(func, AggFunc::Min | AggFunc::Max) && !distinct {
                    let mut args = vec![arg, self.expr()?];
                    while self.eat_sym(",") {
                        args.push(self.expr()?);
                    }
                    self.expect_sym(")")?;
                    return Ok(Expr::Func { name, args });
                }
                return Err(format!("{name}() takes one argument"));
            }
            self.expect_sym(")")?;
            return Ok(Expr::Agg {
                func,
                arg: Some(Box::new(arg)),
                distinct,
            });
        }
        let mut args = Vec::new();
        if !self.eat_sym(")") {
            args.push(self.expr()?);
            while self.eat_sym(",") {
                args.push(self.expr()?);
            }
            self.expect_sym(")")?;
        }
        let arity_ok = match name.as_str() {
            "length" | "upper" | "lower" | "abs" | "typeof" => args.len() == 1,
            "coalesce" => args.len() >= 2,
            "ifnull" | "nullif" => args.len() == 2,
            _ => return Err(format!("no such function: {name}")),
        };
        if !arity_ok {
            return Err(format!("wrong number of arguments to function {name}()"));
        }
        Ok(Expr::Func { name, args })
    }
}

fn describe(t: &Tok) -> String {
    match t {
        Tok::Word(w) => format!("\"{w}\""),
        Tok::Quoted(w) => format!("\"{w}\""),
        Tok::Int(n) => n.to_string(),
        Tok::Str(s) => format!("'{s}'"),
        Tok::Sym(s) => format!("'{s}'"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_join_with_everything() {
        let stmts = parse(
            "SELECT u.name, count(*) AS n FROM users u JOIN orders o ON o.user_id = u.id \
             WHERE o.total > 10 AND u.name LIKE 'a%' GROUP BY u.name HAVING count(*) > 1 \
             ORDER BY n DESC, u.name LIMIT 5 OFFSET 2;",
        )
        .unwrap();
        let Stmt::Select(s) = &stmts[0] else { panic!() };
        assert_eq!(s.from.len(), 2);
        assert_eq!(s.from[1].alias, "o");
        assert!(s.filter.is_some() && s.having.is_some());
        assert_eq!(s.order_by.len(), 2);
        assert!(s.order_by[0].desc);
    }

    #[test]
    fn precedence() {
        let Stmt::Select(s) = &parse("select 1 + 2 * 3 = 7 and not 0").unwrap()[0] else {
            panic!()
        };
        let SelectItem::Expr { expr, .. } = &s.items[0] else {
            panic!()
        };
        assert_eq!(show(expr), "1 + 2 * 3 = 7 AND NOT 0");
        let Expr::Binary(BinOp::And, l, _) = expr else {
            panic!("{expr:?}")
        };
        assert!(matches!(**l, Expr::Binary(BinOp::Eq, _, _)));
    }

    #[test]
    fn errors_point_at_the_problem() {
        let e = parse("select from").unwrap_err();
        assert!(e.contains("expected an expression"), "{e}");
        assert!(parse("selec 1").unwrap_err().contains("expected a statement"));
        assert!(parse("select 'abc").unwrap_err().contains("unterminated"));
    }
}
