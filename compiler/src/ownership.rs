//! Conservative ownership and borrowing state for Mosh places.
//!
//! This module is the reusable analysis engine. The parser/type checker must
//! translate source-level bindings and lexical borrow scopes into these
//! operations; exposing this module does not by itself enable borrow syntax.

use std::collections::{HashMap, HashSet};
use std::fmt;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Projection {
    Field(String),
    ConstantIndex(usize),
    DynamicIndex,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Place {
    pub root: String,
    pub projections: Vec<Projection>,
}

impl Place {
    pub fn new(root: impl Into<String>) -> Self {
        Self { root: root.into(), projections: Vec::new() }
    }

    pub fn field(mut self, name: impl Into<String>) -> Self {
        self.projections.push(Projection::Field(name.into()));
        self
    }

    pub fn index(mut self, index: usize) -> Self {
        self.projections.push(Projection::ConstantIndex(index));
        self
    }

    pub fn dynamic_index(mut self) -> Self {
        self.projections.push(Projection::DynamicIndex);
        self
    }

    fn overlaps(&self, other: &Self) -> bool {
        if self.root != other.root {
            return false;
        }
        for (left, right) in self.projections.iter().zip(&other.projections) {
            let same = match (left, right) {
                (Projection::Field(a), Projection::Field(b)) => a == b,
                (Projection::ConstantIndex(a), Projection::ConstantIndex(b)) => a == b,
                (Projection::DynamicIndex, Projection::ConstantIndex(_))
                | (Projection::ConstantIndex(_), Projection::DynamicIndex)
                | (Projection::DynamicIndex, Projection::DynamicIndex) => true,
                _ => false,
            };
            if !same {
                return false;
            }
        }
        // One place is an ancestor of the other, so they overlap.
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BorrowKind {
    Shared,
    Exclusive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BorrowId(u64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OwnershipError {
    UseAfterMove(Place),
    MoveWhileBorrowed(Place),
    BorrowOfMovedValue(Place),
    ReadWhileExclusivelyBorrowed(Place),
    ConflictingBorrow(Place),
    UnknownBorrow(BorrowId),
    BorrowIdExhausted,
    BorrowedValueAtScopeExit(Place),
    OwnerOutOfScope(Place),
}

impl fmt::Display for OwnershipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UseAfterMove(place) => write!(f, "use of moved value '{}'", place.root),
            Self::MoveWhileBorrowed(place) => write!(f, "cannot move '{}' while it is borrowed", place.root),
            Self::BorrowOfMovedValue(place) => write!(f, "cannot borrow moved value '{}'", place.root),
            Self::ReadWhileExclusivelyBorrowed(place) => write!(f, "cannot read '{}' while it is mutably borrowed", place.root),
            Self::ConflictingBorrow(place) => write!(f, "conflicting borrow of '{}'", place.root),
            Self::UnknownBorrow(id) => write!(f, "unknown borrow handle {}", id.0),
            Self::BorrowIdExhausted => write!(f, "borrow identifier space exhausted"),
            Self::BorrowedValueAtScopeExit(place) => write!(f, "cannot end the scope of '{}' while it is borrowed", place.root),
            Self::OwnerOutOfScope(place) => write!(f, "owner '{}' is out of scope", place.root),
        }
    }
}

impl std::error::Error for OwnershipError {}

#[derive(Debug, Clone, Default)]
pub struct OwnershipState {
    moved: HashSet<Place>,
    dead: HashSet<String>,
    borrows: HashMap<BorrowId, (Place, BorrowKind)>,
    next_borrow_id: u64,
}

impl OwnershipState {
    pub fn new() -> Self { Self::default() }

    fn is_out_of_scope(&self, place: &Place) -> bool {
        self.dead.contains(&place.root)
    }

    fn is_moved(&self, place: &Place) -> bool {
        self.moved.iter().any(|moved| moved.overlaps(place))
    }

    fn check_borrow_conflict(&self, place: &Place, kind: BorrowKind) -> bool {
        self.borrows.values().any(|(borrowed, existing)| {
            borrowed.overlaps(place)
                && (kind == BorrowKind::Exclusive || *existing == BorrowKind::Exclusive)
        })
    }

    pub fn read(&self, place: &Place) -> Result<(), OwnershipError> {
        if self.is_out_of_scope(place) {
            return Err(OwnershipError::OwnerOutOfScope(place.clone()));
        }
        if self.is_moved(place) {
            return Err(OwnershipError::UseAfterMove(place.clone()));
        }
        if self.borrows.values().any(|(borrowed, kind)| {
            borrowed.overlaps(place) && *kind == BorrowKind::Exclusive
        }) {
            return Err(OwnershipError::ReadWhileExclusivelyBorrowed(place.clone()));
        }
        Ok(())
    }

    pub fn move_out(&mut self, place: Place) -> Result<(), OwnershipError> {
        self.read(&place)?;
        if self.borrows.values().any(|(borrowed, _)| borrowed.overlaps(&place)) {
            return Err(OwnershipError::MoveWhileBorrowed(place));
        }
        self.moved.insert(place);
        Ok(())
    }

    pub fn borrow(&mut self, place: Place, kind: BorrowKind) -> Result<BorrowId, OwnershipError> {
        if self.is_out_of_scope(&place) {
            return Err(OwnershipError::OwnerOutOfScope(place));
        }
        if self.is_moved(&place) {
            return Err(OwnershipError::BorrowOfMovedValue(place));
        }
        if self.check_borrow_conflict(&place, kind) {
            return Err(OwnershipError::ConflictingBorrow(place));
        }
        let next_borrow_id = self.next_borrow_id.checked_add(1)
            .ok_or(OwnershipError::BorrowIdExhausted)?;
        let id = BorrowId(self.next_borrow_id);
        self.next_borrow_id = next_borrow_id;
        self.borrows.insert(id, (place, kind));
        Ok(id)
    }

    pub fn release(&mut self, id: BorrowId) -> Result<(), OwnershipError> {
        self.borrows.remove(&id).map(|_| ())
            .ok_or(OwnershipError::UnknownBorrow(id))
    }

    /// End a complete call/block borrow scope atomically.
    ///
    /// All handles are validated before any borrow is removed. This prevents
    /// a bookkeeping error from silently leaving only part of a scope active.
    pub fn release_scope(&mut self, ids: &[BorrowId]) -> Result<(), OwnershipError> {
        if let Some(id) = ids.iter().find(|id| !self.borrows.contains_key(id)) {
            return Err(OwnershipError::UnknownBorrow(*id));
        }
        for id in ids {
            self.borrows.remove(id);
        }
        Ok(())
    }

    /// Reinitialize a place, clearing its moved state and any moved children.
    /// A moved ancestor remains moved; callers must prove that the whole
    /// aggregate has been reconstructed before clearing that ancestor.
    pub fn reinitialize(&mut self, place: &Place) {
        self.moved.retain(|moved| {
            !(place.root == moved.root
                && place.projections.len() <= moved.projections.len()
                && place.projections == moved.projections[..place.projections.len()])
        });
    }

    /// Merge control-flow paths conservatively: a place is considered moved
    /// if it was moved on either incoming path. Borrow sets are unioned.
    pub fn join(left: &Self, right: &Self) -> Self {
        let mut joined = left.clone();
        joined.moved.extend(right.moved.iter().cloned());
        joined.dead.extend(right.dead.iter().cloned());
        for (id, borrow) in &right.borrows {
            joined.borrows.entry(*id).or_insert_with(|| borrow.clone());
        }
        joined.next_borrow_id = left.next_borrow_id.max(right.next_borrow_id);
        joined
    }

    /// End a lexical binding scope. The operation is atomic: it refuses to
    /// discard owner state while any place rooted in that scope is borrowed.
    /// Moved-state records for dead bindings are removed after validation.
    pub fn end_scope(&mut self, roots: &[String]) -> Result<(), OwnershipError> {
        if let Some((place, _)) = self.borrows.values().find(|(place, _)| roots.contains(&place.root)) {
            return Err(OwnershipError::BorrowedValueAtScopeExit(place.clone()));
        }
        self.moved.retain(|place| !roots.contains(&place.root));
        self.dead.extend(roots.iter().cloned());
        Ok(())
    }

    pub fn active_borrow_count(&self) -> usize { self.borrows.len() }
    pub fn moved_place_count(&self) -> usize { self.moved.len() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrow_identifier_exhaustion_returns_an_error_without_panicking() {
        let mut state = OwnershipState::new();
        state.next_borrow_id = u64::MAX;
        let result = state.borrow(Place::new("value"), BorrowKind::Shared);
        assert_eq!(result, Err(OwnershipError::BorrowIdExhausted));
        assert_eq!(state.active_borrow_count(), 0);
    }

    #[test]
    fn moving_a_binding_rejects_later_reads_until_reinitialized() {
        let mut state = OwnershipState::new();
        let value = Place::new("message");
        state.move_out(value.clone()).unwrap();
        assert!(matches!(state.read(&value), Err(OwnershipError::UseAfterMove(_))));
        state.reinitialize(&value);
        assert!(state.read(&value).is_ok());
    }

    #[test]
    fn disjoint_fields_can_be_moved_independently() {
        let mut state = OwnershipState::new();
        let left = Place::new("point").field("x");
        let right = Place::new("point").field("y");
        state.move_out(left.clone()).unwrap();
        assert!(matches!(state.read(&left), Err(OwnershipError::UseAfterMove(_))));
        assert!(state.read(&right).is_ok());
    }

    #[test]
    fn dynamic_indices_overlap_constant_indices() {
        let mut state = OwnershipState::new();
        state.move_out(Place::new("items").dynamic_index()).unwrap();
        assert!(matches!(
            state.read(&Place::new("items").index(3)),
            Err(OwnershipError::UseAfterMove(_))
        ));
    }

    #[test]
    fn scope_exit_marks_owner_dead_and_rejects_future_access() {
        let mut state = OwnershipState::new();
        let root = "local#12".to_owned();
        let place = Place::new(root.clone());
        state.end_scope(&[root]).unwrap();
        assert!(matches!(state.read(&place), Err(OwnershipError::OwnerOutOfScope(_))));
        assert!(matches!(state.borrow(place, BorrowKind::Shared), Err(OwnershipError::OwnerOutOfScope(_))));
    }

    #[test]
    fn scope_exit_refuses_to_destroy_a_borrowed_owner_atomically() {
        let mut state = OwnershipState::new();
        let root = "temporary#7".to_owned();
        let place = Place::new(root.clone());
        let borrow = state.borrow(place.clone(), BorrowKind::Shared).unwrap();
        state.move_out(Place::new("other#8")).unwrap();
        assert!(matches!(state.end_scope(&[root.clone()]), Err(OwnershipError::BorrowedValueAtScopeExit(_))));
        assert_eq!(state.active_borrow_count(), 1);
        assert!(state.release(borrow).is_ok());
        assert!(state.end_scope(&[root]).is_ok());
    }

    #[test]
    fn shared_borrows_coexist_but_exclusive_borrows_conflict() {
        let mut state = OwnershipState::new();
        let place = Place::new("data");
        let first = state.borrow(place.clone(), BorrowKind::Shared).unwrap();
        let second = state.borrow(place.clone(), BorrowKind::Shared).unwrap();
        assert!(matches!(
            state.borrow(place.clone(), BorrowKind::Exclusive),
            Err(OwnershipError::ConflictingBorrow(_))
        ));
        state.release(first).unwrap();
        state.release(second).unwrap();
        assert!(state.borrow(place, BorrowKind::Exclusive).is_ok());
    }

    #[test]
    fn exclusive_borrow_blocks_reads_until_released() {
        let mut state = OwnershipState::new();
        let place = Place::new("buffer");
        let borrow = state.borrow(place.clone(), BorrowKind::Exclusive).unwrap();
        assert!(matches!(state.read(&place), Err(OwnershipError::ReadWhileExclusivelyBorrowed(_))));
        state.release(borrow).unwrap();
        assert!(state.read(&place).is_ok());
    }

    #[test]
    fn disjoint_fields_allow_independent_exclusive_borrows() {
        let mut state = OwnershipState::new();
        let left = Place::new("pair").field("left");
        let right = Place::new("pair").field("right");
        let first = state.borrow(left.clone(), BorrowKind::Exclusive).unwrap();
        let second = state.borrow(right.clone(), BorrowKind::Exclusive).unwrap();
        assert!(state.read(&left).is_err());
        assert!(state.read(&right).is_err());
        state.release(first).unwrap();
        state.release(second).unwrap();
        assert!(state.read(&left).is_ok());
        assert!(state.read(&right).is_ok());
    }

    #[test]
    fn moving_a_borrowed_place_is_rejected() {
        let mut state = OwnershipState::new();
        let place = Place::new("buffer");
        let borrow = state.borrow(place.clone(), BorrowKind::Shared).unwrap();
        assert!(matches!(
            state.move_out(place),
            Err(OwnershipError::MoveWhileBorrowed(_))
        ));
        state.release(borrow).unwrap();
    }

    #[test]
    fn releasing_a_scope_removes_all_its_borrows() {
        let mut state = OwnershipState::new();
        let first = state.borrow(Place::new("first"), BorrowKind::Shared).unwrap();
        let second = state.borrow(Place::new("second"), BorrowKind::Exclusive).unwrap();
        assert_eq!(state.active_borrow_count(), 2);
        state.release_scope(&[first, second]).unwrap();
        assert_eq!(state.active_borrow_count(), 0);
        assert!(state.read(&Place::new("second")).is_ok());
    }

    #[test]
    fn releasing_a_scope_with_an_unknown_handle_is_atomic() {
        let mut state = OwnershipState::new();
        let active = state.borrow(Place::new("value"), BorrowKind::Shared).unwrap();
        let unknown = BorrowId(u64::MAX);
        assert!(matches!(
            state.release_scope(&[active, unknown]),
            Err(OwnershipError::UnknownBorrow(id)) if id == unknown
        ));
        assert_eq!(state.active_borrow_count(), 1);
        assert!(state.read(&Place::new("value")).is_ok());
        state.release(active).unwrap();
    }

    #[test]
    fn branch_join_treats_move_on_either_path_as_moved() {
        let mut left = OwnershipState::new();
        let right = OwnershipState::new();
        let place = Place::new("name");
        left.move_out(place.clone()).unwrap();
        let joined = OwnershipState::join(&left, &right);
        assert!(matches!(joined.read(&place), Err(OwnershipError::UseAfterMove(_))));
    }

    #[test]
    fn reinitializing_a_field_does_not_clear_a_moved_sibling() {
        let mut state = OwnershipState::new();
        let x = Place::new("pair").field("x");
        let y = Place::new("pair").field("y");
        state.move_out(x.clone()).unwrap();
        state.move_out(y.clone()).unwrap();
        state.reinitialize(&x);
        assert!(state.read(&x).is_ok());
        assert!(matches!(state.read(&y), Err(OwnershipError::UseAfterMove(_))));
    }
}