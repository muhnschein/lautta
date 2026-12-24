// SPDX-License-Identifier: LGPL-2.1-or-later

use qmetaobject::QAbstractListModel;

pub(crate) trait KeyedRows: QAbstractListModel {
    type Row: PartialEq;

    fn rows_mut(&mut self) -> &mut Vec<Self::Row>;
    fn same_item(a: &Self::Row, b: &Self::Row) -> bool;
}

pub(crate) fn update_rows<M: KeyedRows>(model: &mut M, mut new: Vec<M::Row>) {
    let (start, removed, inserted) = splice(model.rows_mut(), &new, M::same_item);
    if removed > 0 {
        model.begin_remove_rows(start as i32, (start + removed - 1) as i32);
        model.rows_mut().drain(start..start + removed);
        model.end_remove_rows();
    }
    if inserted > 0 {
        model.begin_insert_rows(start as i32, (start + inserted - 1) as i32);
        let added: Vec<M::Row> = new.drain(start..start + inserted).collect();
        model.rows_mut().splice(start..start, added);
        model.end_insert_rows();
    }
    for (i, row) in new.into_iter().enumerate() {
        let at = if i < start { i } else { i + inserted };
        if model.rows_mut()[at] != row {
            model.rows_mut()[at] = row;
            let index = model.row_index(at as i32);
            model.data_changed(index, index);
        }
    }
}

fn splice<R>(old: &[R], new: &[R], same: impl Fn(&R, &R) -> bool) -> (usize, usize, usize) {
    let start = old.iter().zip(new).take_while(|(a, b)| same(a, b)).count();
    let end = old[start..]
        .iter()
        .rev()
        .zip(new[start..].iter().rev())
        .take_while(|(a, b)| same(a, b))
        .count();
    (start, old.len() - start - end, new.len() - start - end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splice_keeps_the_rows_around_a_change() {
        let change = |old: &[&str], new: &[&str]| splice(old, new, |a, b| a == b);
        let old = ["fav1", "fav2", "docs", "nas"];
        assert_eq!(change(&old, &old), (4, 0, 0));
        assert_eq!(change(&old, &["fav2", "docs", "nas"]), (0, 1, 0));
        assert_eq!(change(&old, &["fav1", "fav2", "fav3", "docs", "nas"]), (2, 0, 1));
        assert_eq!(change(&old, &["fav1", "fav2", "docs", "nas", "near0"]), (4, 0, 1));
        assert_eq!(change(&old, &["fav1", "x", "docs", "nas"]), (1, 1, 1));
        assert_eq!(change(&[], &["a", "b"]), (0, 0, 2));
        assert_eq!(change(&["a", "b"], &[]), (0, 2, 0));
        assert_eq!(change(&["a", "a"], &["a"]), (1, 1, 0));
    }
}
