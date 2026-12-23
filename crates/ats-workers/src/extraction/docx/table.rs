//! The cell shading a table style gives (ECMA-376 17.7.6): the conditional formats that the
//! table's `w:tblLook` turns on, the later ones winning.

use std::collections::HashMap;

/// The conditions, lowest precedence first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Condition {
    Whole,
    OddColumns,
    EvenColumns,
    OddRows,
    EvenRows,
    FirstColumn,
    LastColumn,
    FirstRow,
    LastRow,
    TopRight,
    TopLeft,
    BottomRight,
    BottomLeft,
}

impl Condition {
    pub(super) fn named(name: &str) -> Option<Self> {
        Some(match name {
            "wholeTable" => Self::Whole,
            "band1Vert" => Self::OddColumns,
            "band2Vert" => Self::EvenColumns,
            "band1Horz" => Self::OddRows,
            "band2Horz" => Self::EvenRows,
            "firstCol" => Self::FirstColumn,
            "lastCol" => Self::LastColumn,
            "firstRow" => Self::FirstRow,
            "lastRow" => Self::LastRow,
            "neCell" => Self::TopRight,
            "nwCell" => Self::TopLeft,
            "seCell" => Self::BottomRight,
            "swCell" => Self::BottomLeft,
            _ => return None,
        })
    }
}

/// Which conditional formats a table asks for.
#[derive(Debug, Clone, Copy)]
pub(super) struct Look {
    pub(super) first_row: bool,
    pub(super) last_row: bool,
    pub(super) first_column: bool,
    pub(super) last_column: bool,
    pub(super) row_bands: bool,
    pub(super) column_bands: bool,
}

/// The shading of a table's cells: what each condition paints, and where each applies.
#[derive(Debug, Clone)]
pub(super) struct TableShading<S> {
    pub(super) shades: HashMap<Condition, S>,
    pub(super) look: Look,
    /// The rows and columns in one band.
    pub(super) band: (usize, usize),
    pub(super) rows: usize,
}

impl<S: Copy> TableShading<S> {
    /// The shading of the cell at `column` of `columns` in `row`.
    pub(super) fn of(&self, row: usize, column: usize, columns: usize) -> Option<S> {
        let look = self.look;
        let top = look.first_row && row == 0;
        let bottom = look.last_row && row + 1 == self.rows;
        let left = look.first_column && column == 0;
        let right = look.last_column && column + 1 == columns;
        // Bands count from the first row or column that is not a header.
        let odd = |index: usize, header: bool, size: usize| {
            ((index - usize::from(header)) / size.max(1)).is_multiple_of(2)
        };
        let row_band = (look.row_bands && !top && !bottom).then(|| {
            if odd(row, look.first_row, self.band.0) {
                Condition::OddRows
            } else {
                Condition::EvenRows
            }
        });
        let column_band = (look.column_bands && !left && !right).then(|| {
            if odd(column, look.first_column, self.band.1) {
                Condition::OddColumns
            } else {
                Condition::EvenColumns
            }
        });
        [
            (bottom && left).then_some(Condition::BottomLeft),
            (bottom && right).then_some(Condition::BottomRight),
            (top && left).then_some(Condition::TopLeft),
            (top && right).then_some(Condition::TopRight),
            bottom.then_some(Condition::LastRow),
            top.then_some(Condition::FirstRow),
            right.then_some(Condition::LastColumn),
            left.then_some(Condition::FirstColumn),
            row_band,
            column_band,
            Some(Condition::Whole),
        ]
        .into_iter()
        .flatten()
        .find_map(|condition| self.shades.get(&condition).copied())
    }
}
