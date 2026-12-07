//! The tree view of a collection: forge, namespace, repository, worktrees.
use crate::{
    color::{self, out},
    layout::Repo,
};
use indexmap::IndexMap;

pub struct Row {
    pub forge: String,
    pub owner: String,
    pub line: String,
    /// Lines directly below this one.
    pub nested: Vec<String>,
}

impl Row {
    pub fn new(repo: &Repo, line: String) -> Self {
        Self {
            forge: out(color::FORGE, &repo.forge),
            owner: out(color::NAMESPACE, &repo.owner),
            line,
            nested: Vec::new(),
        }
    }
}

fn arms(last: bool) -> (&'static str, &'static str) {
    if last {
        ("└─", "  ")
    } else {
        ("├─", "│  ")
    }
}

/// Every item with its arm and the indent of the lines below it.
fn branches<T>(items: &[T]) -> impl Iterator<Item = (&T, &'static str, &'static str)> {
    items.iter().enumerate().map(|(i, item)| {
        let (arm, indent) = arms(i + 1 == items.len());
        (item, arm, indent)
    })
}

/// Rows with the same group names share a branch.
pub fn print(rows: &[Row]) {
    if rows.is_empty() {
        return;
    }
    let mut groups = IndexMap::<&str, IndexMap<&str, Vec<&Row>>>::new();
    for row in rows {
        groups
            .entry(&row.forge)
            .or_default()
            .entry(&row.owner)
            .or_default()
            .push(row);
    }
    let mut lines = Vec::new();
    for ((forge, owners), arm, a) in branches(&Vec::from_iter(groups)) {
        lines.push((arm.to_owned(), *forge));
        for ((owner, rows), arm, b) in branches(&Vec::from_iter(owners)) {
            lines.push((format!("{a}{arm}"), **owner));
            for (row, arm, c) in branches(rows) {
                lines.push((format!("{a}{b}{arm}"), &row.line));
                for (line, arm, _) in branches(&row.nested) {
                    lines.push((format!("{a}{b}{c}{arm}"), line));
                }
            }
        }
    }
    for (arms, line) in lines {
        println!("  {}{line}", out(color::DIM, arms));
    }
    println!();
}
