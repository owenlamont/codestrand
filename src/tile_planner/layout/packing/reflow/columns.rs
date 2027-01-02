use super::{Tile, swap::Rect};
use glam::DVec2;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Column {
    pub rows: Vec<Vec<usize>>,
    pub upward: bool,
    pub reversed: Vec<bool>,
}

pub(super) fn from_slots(slots: &[Vec<usize>]) -> Vec<Column> {
    slots
        .iter()
        .enumerate()
        .map(|(index, members)| Column::from_members(index, members))
        .collect()
}

impl Column {
    pub(super) fn from_members(index: usize, members: &[usize]) -> Self {
        Self {
            rows: members.iter().map(|&id| vec![id]).collect(),
            upward: index % 2 == 1,
            reversed: vec![false; members.len()],
        }
    }

    pub(super) fn heap_bytes(&self) -> u128 {
        super::buffer_bytes(&self.rows)
            + super::buffer_bytes(&self.reversed)
            + self.rows.iter().map(super::buffer_bytes).sum::<u128>()
    }

    pub fn members(&self) -> impl Iterator<Item = usize> + '_ {
        self.rows.iter().flatten().copied()
    }

    pub(super) fn archive_neighbour(
        &self,
        id: usize,
        present: impl Fn(usize) -> bool,
    ) -> Option<usize> {
        let mut members = self.members().filter(|&member| present(member));
        let mut previous = None;
        while let Some(member) = members.next() {
            if member == id {
                return previous.or_else(|| members.next());
            }
            previous = Some(member);
        }
        None
    }

    pub(super) fn remove(&mut self, guest: usize) {
        for row in &mut self.rows {
            row.retain(|&id| id != guest);
        }
        (self.rows, self.reversed) = std::mem::take(&mut self.rows)
            .into_iter()
            .zip(std::mem::take(&mut self.reversed))
            .filter(|(row, _)| !row.is_empty())
            .unzip();
    }
}

#[cfg(test)]
pub(super) fn cells(
    field: Rect,
    columns: &[Column],
    areas: &[f64],
) -> Vec<Option<Tile>> {
    rectangles(field, columns, areas)
        .into_iter()
        .map(|cell| cell.map(Rect::tile))
        .collect()
}

#[cfg(test)]
pub(super) fn rectangles(
    field: Rect,
    columns: &[Column],
    areas: &[f64],
) -> Vec<Option<Rect>> {
    partition(field, columns, areas, false)
}

pub(super) fn including_empty(
    field: Rect,
    columns: &[Column],
    areas: &[f64],
) -> Vec<Option<Tile>> {
    partition(field, columns, areas, true)
        .into_iter()
        .map(|cell| cell.map(Rect::tile))
        .collect()
}

fn partition(
    field: Rect,
    columns: &[Column],
    areas: &[f64],
    empty: bool,
) -> Vec<Option<Rect>> {
    let mut result = vec![None; areas.len()];
    let height = field.high.y - field.low.y;
    let mut x = field.low.x;
    for (index, column) in columns.iter().enumerate() {
        let total = column.members().map(|i| areas[i]).sum::<f64>();
        if total <= f64::EPSILON && !empty {
            continue;
        }
        let right = if index + 1 == columns.len() {
            field.high.x
        } else {
            x + total / height
        };
        let width = right - x;
        let mut y = if column.upward {
            field.low.y
        } else {
            field.high.y
        };
        for (row_index, row) in column.rows.iter().enumerate() {
            let row_area = row.iter().map(|&i| areas[i]).sum::<f64>();
            if row_area <= f64::EPSILON && !empty {
                continue;
            }
            let last = row_index + 1 == column.rows.len();
            let edge = if last {
                if column.upward {
                    field.high.y
                } else {
                    field.low.y
                }
            } else if width <= f64::EPSILON {
                y
            } else if column.upward {
                y + row_area / width
            } else {
                y - row_area / width
            };
            let low = y.min(edge);
            let high = y.max(edge);
            let mut left = x;
            for position in 0..row.len() {
                let member = if column.reversed[row_index] {
                    row[row.len() - position - 1]
                } else {
                    row[position]
                };
                let next = if position + 1 == row.len() {
                    right
                } else if high - low <= f64::EPSILON {
                    left
                } else {
                    left + areas[member] / (high - low)
                };
                result[member] = Some(Rect {
                    low: DVec2::new(left, low),
                    high: DVec2::new(next, high),
                });
                left = next;
            }
            y = edge;
        }
        x = right;
    }
    result
}
