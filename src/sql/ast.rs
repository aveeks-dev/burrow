use crate::value::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Integer,
    Text,
}

#[derive(Clone, Debug)]
pub struct ColumnDef {
    pub name: String,
    pub ty: Type,
    pub primary_key: bool,
    pub not_null: bool,
}

#[derive(Clone, Debug)]
pub enum Stmt {
    CreateTable {
        name: String,
        columns: Vec<ColumnDef>,
        if_not_exists: bool,
    },
    CreateIndex {
        name: String,
        table: String,
        column: String,
        if_not_exists: bool,
    },
    Insert {
        table: String,
        columns: Option<Vec<String>>,
        rows: Vec<Vec<Expr>>,
    },
    Select(Box<Select>),
    Update {
        table: String,
        sets: Vec<(String, Expr)>,
        filter: Option<Expr>,
    },
    Delete {
        table: String,
        filter: Option<Expr>,
    },
    Begin,
    Commit,
    Rollback,
    Explain(Box<Stmt>),
}

#[derive(Clone, Debug)]
pub struct TableRef {
    pub name: String,
    pub alias: String,
}

#[derive(Clone, Debug)]
pub enum SelectItem {
    Star,
    TableStar(String),
    Expr { expr: Expr, alias: Option<String> },
}

#[derive(Clone, Debug)]
pub struct OrderTerm {
    pub expr: Expr,
    pub desc: bool,
}

#[derive(Clone, Debug)]
pub struct Select {
    pub distinct: bool,
    pub items: Vec<SelectItem>,
    pub from: Vec<TableRef>,
    /// WHERE plus every JOIN ... ON condition (all joins are inner joins).
    pub filter: Option<Expr>,
    pub group_by: Vec<Expr>,
    pub having: Option<Expr>,
    pub order_by: Vec<OrderTerm>,
    pub limit: Option<Expr>,
    pub offset: Option<Expr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Concat,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    And,
    Or,
}

impl BinOp {
    pub fn symbol(self) -> &'static str {
        use BinOp::*;
        match self {
            Add => "+",
            Sub => "-",
            Mul => "*",
            Div => "/",
            Rem => "%",
            Concat => "||",
            Eq => "=",
            Ne => "!=",
            Lt => "<",
            Le => "<=",
            Gt => ">",
            Ge => ">=",
            And => "AND",
            Or => "OR",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AggFunc {
    Count,
    Sum,
    Min,
    Max,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Lit(Value),
    Column {
        table: Option<String>,
        name: String,
    },
    Neg(Box<Expr>),
    Not(Box<Expr>),
    Binary(BinOp, Box<Expr>, Box<Expr>),
    IsNull {
        expr: Box<Expr>,
        negated: bool,
    },
    InList {
        expr: Box<Expr>,
        list: Vec<Expr>,
        negated: bool,
    },
    Between {
        expr: Box<Expr>,
        lo: Box<Expr>,
        hi: Box<Expr>,
        negated: bool,
    },
    Like {
        expr: Box<Expr>,
        pattern: Box<Expr>,
        negated: bool,
    },
    Func {
        name: String,
        args: Vec<Expr>,
    },
    /// `arg` is None for COUNT(*).
    Agg {
        func: AggFunc,
        arg: Option<Box<Expr>>,
        distinct: bool,
    },
}

impl Expr {
    pub fn bin(op: BinOp, l: Expr, r: Expr) -> Expr {
        Expr::Binary(op, Box::new(l), Box::new(r))
    }

    pub fn contains_agg(&self) -> bool {
        let mut found = false;
        self.walk(&mut |e| found |= matches!(e, Expr::Agg { .. }));
        found
    }

    /// Visit this expression and every sub-expression.
    pub fn walk(&self, f: &mut dyn FnMut(&Expr)) {
        f(self);
        match self {
            Expr::Lit(_) | Expr::Column { .. } => {}
            Expr::Neg(e) | Expr::Not(e) => e.walk(f),
            Expr::Binary(_, l, r) => {
                l.walk(f);
                r.walk(f);
            }
            Expr::IsNull { expr, .. } => expr.walk(f),
            Expr::InList { expr, list, .. } => {
                expr.walk(f);
                list.iter().for_each(|e| e.walk(f));
            }
            Expr::Between { expr, lo, hi, .. } => {
                expr.walk(f);
                lo.walk(f);
                hi.walk(f);
            }
            Expr::Like { expr, pattern, .. } => {
                expr.walk(f);
                pattern.walk(f);
            }
            Expr::Func { args, .. } => args.iter().for_each(|e| e.walk(f)),
            Expr::Agg { arg, .. } => {
                if let Some(a) = arg {
                    a.walk(f)
                }
            }
        }
    }
}

fn prec(op: BinOp) -> u8 {
    use BinOp::*;
    match op {
        Or => 1,
        And => 2,
        Eq | Ne | Lt | Le | Gt | Ge => 4,
        Add | Sub => 5,
        Mul | Div | Rem => 6,
        Concat => 7,
    }
}

/// SQL text for an expression, used in EXPLAIN output and column headers.
pub fn show(e: &Expr) -> String {
    match e {
        Expr::Lit(Value::Text(s)) => format!("'{}'", s.replace('\'', "''")),
        Expr::Lit(v) => v.to_string(),
        Expr::Column { table: Some(t), name } => format!("{t}.{name}"),
        Expr::Column { table: None, name } => name.clone(),
        Expr::Neg(e) => format!("-{}", show(e)),
        Expr::Not(e) => format!("NOT {}", show(e)),
        Expr::Binary(op, l, r) => {
            let side = |e: &Expr, right: bool| match e {
                Expr::Binary(inner, ..) if prec(*inner) < prec(*op) || (right && prec(*inner) == prec(*op)) => {
                    format!("({})", show(e))
                }
                _ => show(e),
            };
            format!("{} {} {}", side(l, false), op.symbol(), side(r, true))
        }
        Expr::IsNull { expr, negated } => format!("{} IS {}NULL", show(expr), if *negated { "NOT " } else { "" }),
        Expr::InList { expr, list, negated } => format!(
            "{} {}IN ({})",
            show(expr),
            if *negated { "NOT " } else { "" },
            list.iter().map(show).collect::<Vec<_>>().join(", ")
        ),
        Expr::Between { expr, lo, hi, negated } => format!(
            "{} {}BETWEEN {} AND {}",
            show(expr),
            if *negated { "NOT " } else { "" },
            show(lo),
            show(hi)
        ),
        Expr::Like { expr, pattern, negated } => {
            format!(
                "{} {}LIKE {}",
                show(expr),
                if *negated { "NOT " } else { "" },
                show(pattern)
            )
        }
        Expr::Func { name, args } => format!("{}({})", name, args.iter().map(show).collect::<Vec<_>>().join(", ")),
        Expr::Agg { func, arg, distinct } => {
            let f = match func {
                AggFunc::Count => "count",
                AggFunc::Sum => "sum",
                AggFunc::Min => "min",
                AggFunc::Max => "max",
            };
            match arg {
                None => format!("{f}(*)"),
                Some(a) => format!("{f}({}{})", if *distinct { "DISTINCT " } else { "" }, show(a)),
            }
        }
    }
}
