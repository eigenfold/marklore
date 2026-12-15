//! Tab group model and ordering rules matching Electron (`src/tab-groups.js`).
//!
//! Groups are a light visual and organisational layer over open tabs: each group
//! has a unique id, a trimmed non-empty name (at most 40 characters), a colour
//! from the 6-hue palette, and a collapsed flag. Empty groups are pruned
//! automatically, tabs in a group stay contiguous, and ungrouping or closing a
//! group never deletes files on disk.

use std::collections::HashSet;

use marklore_core::i18n::t;

pub const MAX_GROUPS: usize = 100;
pub const MAX_NAME_CHARS: usize = 40;
pub const DEFAULT_NAME: &str = "分组"; // i18n-key

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GroupColor {
    #[default]
    Green,
    Blue,
    Amber,
    Rose,
    Violet,
    Gray,
}

impl GroupColor {
    pub const ALL: [Self; 6] = [
        Self::Green,
        Self::Blue,
        Self::Amber,
        Self::Rose,
        Self::Violet,
        Self::Gray,
    ];

    pub const fn index(self) -> usize {
        match self {
            Self::Green => 0,
            Self::Blue => 1,
            Self::Amber => 2,
            Self::Rose => 3,
            Self::Violet => 4,
            Self::Gray => 5,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Green => "green",
            Self::Blue => "blue",
            Self::Amber => "amber",
            Self::Rose => "rose",
            Self::Violet => "violet",
            Self::Gray => "gray",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Green => t("松绿"),
            Self::Blue => t("雾蓝"),
            Self::Amber => t("琥珀"),
            Self::Rose => t("玫瑰"),
            Self::Violet => t("紫灰"),
            Self::Gray => t("中性灰"),
        }
    }

    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "green" => Self::Green,
            "blue" => Self::Blue,
            "amber" => Self::Amber,
            "rose" => Self::Rose,
            "violet" => Self::Violet,
            "gray" | "grey" => Self::Gray,
            _ => Self::Green,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TabGroup {
    pub id: String,
    pub name: String,
    pub color: GroupColor,
    pub collapsed: bool,
}

pub fn normalize_name(raw: &str) -> String {
    let trimmed: String = raw.trim().chars().take(MAX_NAME_CHARS).collect();
    if trimmed.is_empty() {
        t(DEFAULT_NAME).to_string()
    } else {
        trimmed
    }
}

pub trait GroupedTab {
    type Id: Copy + Eq;
    fn tab_id(&self) -> Self::Id;
    fn group_id(&self) -> Option<&str>;
    fn set_group_id(&mut self, group_id: Option<String>);
}

fn active_id_of<T: GroupedTab>(tabs: &[T], active: Option<usize>) -> Option<T::Id> {
    active.and_then(|ix| tabs.get(ix)).map(|t| t.tab_id())
}

fn restore_active<T: GroupedTab>(tabs: &[T], active: &mut Option<usize>, id: Option<T::Id>) {
    *active = id.and_then(|aid| tabs.iter().position(|t| t.tab_id() == aid));
}

/// Deduplicates groups, normalizes names, prunes empty groups, clears dangling
/// `group_id`s on tabs, and keeps each group's member tabs contiguous at the
/// position of its first member (`tab-groups.js::normalizeGroups`), preserving
/// `*active`.
pub fn normalize_groups<T: GroupedTab>(
    tabs: &mut Vec<T>,
    groups: &mut Vec<TabGroup>,
    active: &mut Option<usize>,
) {
    let active_id = active_id_of(tabs, *active);

    let mut seen = HashSet::new();
    let mut kept = Vec::with_capacity(groups.len().min(MAX_GROUPS));
    for g in groups.drain(..) {
        if g.id.is_empty() || !seen.insert(g.id.clone()) {
            continue;
        }
        if !tabs.iter().any(|t| t.group_id() == Some(g.id.as_str())) {
            continue;
        }
        kept.push(TabGroup {
            id: g.id,
            name: normalize_name(&g.name),
            color: g.color,
            collapsed: g.collapsed,
        });
        if kept.len() >= MAX_GROUPS {
            break;
        }
    }
    *groups = kept;

    let valid: HashSet<String> = groups.iter().map(|g| g.id.clone()).collect();
    for tab in tabs.iter_mut() {
        if let Some(gid) = tab.group_id() {
            if !valid.contains(gid) {
                tab.set_group_id(None);
            }
        }
    }

    // Reorder tabs so members of each group stay contiguous at the first
    // occurrence of that group.
    let mut placed_groups = HashSet::new();
    let mut grouped_buckets: Vec<(String, Vec<T>)> = Vec::new();
    let mut order_slots: Vec<Option<String>> = Vec::with_capacity(tabs.len());
    let mut ungrouped: Vec<T> = Vec::new();

    for tab in tabs.drain(..) {
        if let Some(gid) = tab.group_id().map(str::to_owned) {
            if placed_groups.insert(gid.clone()) {
                order_slots.push(Some(gid.clone()));
                grouped_buckets.push((gid, vec![tab]));
            } else if let Some((_, bucket)) = grouped_buckets.iter_mut().find(|(id, _)| *id == gid) {
                bucket.push(tab);
            }
        } else {
            order_slots.push(None);
            ungrouped.push(tab);
        }
    }

    let mut ungrouped_iter = ungrouped.into_iter();
    for slot in order_slots {
        match slot {
            None => {
                if let Some(t) = ungrouped_iter.next() {
                    tabs.push(t);
                }
            }
            Some(gid) => {
                if let Some(pos) = grouped_buckets.iter().position(|(id, _)| *id == gid) {
                    let (_, bucket) = grouped_buckets.remove(pos);
                    tabs.extend(bucket);
                }
            }
        }
    }

    restore_active(tabs, active, active_id);
}

/// Inserts a newly opened or derived tab (`tab-groups.js::insertDerivedTab`).
/// When `opener_id` belongs to an existing group, the new tab inherits that
/// group and is placed immediately after the opener (or at the end of the
/// group if needed); otherwise it is appended ungrouped.
pub fn insert_derived_tab<T: GroupedTab>(
    tabs: &mut Vec<T>,
    groups: &[TabGroup],
    mut tab: T,
    opener_id: Option<T::Id>,
    active: &mut Option<usize>,
) -> usize {
    let active_id = active_id_of(tabs, *active);
    let opener_ix = opener_id.and_then(|oid| tabs.iter().position(|t| t.tab_id() == oid));
    let opener_group = opener_ix
        .and_then(|ix| tabs[ix].group_id())
        .filter(|gid| groups.iter().any(|g| g.id == *gid))
        .map(str::to_owned);

    tab.set_group_id(opener_group.clone());

    let insert_ix = if let Some(ref gid) = opener_group {
        if let Some(p_ix) = opener_ix {
            if tabs[p_ix].group_id() == Some(gid.as_str()) {
                p_ix + 1
            } else {
                tabs.iter()
                    .rposition(|t| t.group_id() == Some(gid.as_str()))
                    .map_or(tabs.len(), |i| i + 1)
            }
        } else {
            tabs.iter()
                .rposition(|t| t.group_id() == Some(gid.as_str()))
                .map_or(tabs.len(), |i| i + 1)
        }
    } else {
        tabs.len()
    };

    tabs.insert(insert_ix, tab);
    restore_active(tabs, active, active_id);
    insert_ix
}

/// Moves a tab before `before_id` (or to the end when `before_id` is `None`),
/// assigning `group_id` (`tab-groups.js::moveGroupedTab`). If `group_id` is
/// `Some` and `before_id` is missing or not in `group_id`, snaps to the end of
/// `group_id`.
pub fn move_grouped_tab<T: GroupedTab>(
    tabs: &mut Vec<T>,
    active: &mut Option<usize>,
    id: T::Id,
    before_id: Option<T::Id>,
    group_id: Option<String>,
) -> bool {
    let Some(from_ix) = tabs.iter().position(|t| t.tab_id() == id) else {
        return false;
    };
    if before_id == Some(id) {
        return false;
    }
    let active_id = active_id_of(tabs, *active);
    let old_group = tabs[from_ix].group_id().map(str::to_owned);

    let mut tab = tabs.remove(from_ix);
    tab.set_group_id(group_id.clone());

    let mut target = before_id.and_then(|bid| tabs.iter().position(|t| t.tab_id() == bid));
    if let Some(ref gid) = group_id {
        let valid_target = target.is_some_and(|ix| tabs[ix].group_id() == Some(gid.as_str()));
        if !valid_target {
            target = tabs
                .iter()
                .rposition(|t| t.group_id() == Some(gid.as_str()))
                .map(|last| last + 1);
        }
    }
    let insert_ix = target.unwrap_or(tabs.len());
    tabs.insert(insert_ix, tab);
    restore_active(tabs, active, active_id);
    insert_ix != from_ix || old_group != group_id
}

/// Assigns `id` to `group_id` (or `None` to remove from its group). Moving out
/// of a group places the tab right after its old group; moving into a group
/// places it at the end of the target group and expands the target group.
pub fn assign_tab_to_group<T: GroupedTab>(
    tabs: &mut Vec<T>,
    groups: &mut Vec<TabGroup>,
    active: &mut Option<usize>,
    id: T::Id,
    group_id: Option<String>,
) -> bool {
    let Some(ix) = tabs.iter().position(|t| t.tab_id() == id) else {
        return false;
    };
    if tabs[ix].group_id() == group_id.as_deref() {
        return false;
    }
    if let Some(ref gid) = group_id {
        if !groups.iter().any(|g| g.id == *gid) {
            return false;
        }
    }

    let old_group = tabs[ix].group_id().map(str::to_owned);
    let after = if group_id.is_none() {
        old_group.as_deref().and_then(|og| {
            tabs.iter()
                .rposition(|t| t.group_id() == Some(og))
                .and_then(|last| tabs.get(last + 1))
                .map(|t| t.tab_id())
        })
    } else {
        None
    };

    let changed = move_grouped_tab(tabs, active, id, after, group_id.clone());
    if let Some(ref gid) = group_id {
        if let Some(g) = groups.iter_mut().find(|g| g.id == *gid) {
            g.collapsed = false;
        }
    }
    normalize_groups(tabs, groups, active);
    changed
}

/// Moves all tabs of `group_id` as one contiguous unit before `before_id`,
/// snapping to the start of `before_id`'s group if `before_id` is grouped so no
/// group is ever split (`tab-groups.js::moveGroup`).
pub fn move_group<T: GroupedTab>(
    tabs: &mut Vec<T>,
    active: &mut Option<usize>,
    group_id: &str,
    before_id: Option<T::Id>,
) -> bool {
    let member_ids: Vec<T::Id> = tabs
        .iter()
        .filter(|t| t.group_id() == Some(group_id))
        .map(|t| t.tab_id())
        .collect();
    if member_ids.is_empty() {
        return false;
    }
    if before_id.is_some_and(|bid| member_ids.contains(&bid)) {
        return false;
    }

    let active_id = active_id_of(tabs, *active);
    let before_order: Vec<T::Id> = tabs.iter().map(|t| t.tab_id()).collect();

    let mut members = Vec::with_capacity(member_ids.len());
    let mut rest = Vec::with_capacity(tabs.len().saturating_sub(member_ids.len()));
    for t in tabs.drain(..) {
        if t.group_id() == Some(group_id) {
            members.push(t);
        } else {
            rest.push(t);
        }
    }

    let mut target = before_id.and_then(|bid| rest.iter().position(|t| t.tab_id() == bid));
    if let Some(ix) = target {
        if let Some(target_gid) = rest[ix].group_id().map(str::to_owned) {
            if let Some(first_ix) = rest.iter().position(|t| t.group_id() == Some(target_gid.as_str())) {
                target = Some(first_ix);
            }
        }
    }
    let insert_ix = target.unwrap_or(rest.len());
    rest.splice(insert_ix..insert_ix, members);
    *tabs = rest;
    restore_active(tabs, active, active_id);
    let after_order: Vec<T::Id> = tabs.iter().map(|t| t.tab_id()).collect();
    before_order != after_order
}

/// Moves a group one unit left (`dir < 0`) or right (`dir > 0`) across
/// adjacent ungrouped tabs and other groups (`tab-bar.js` Ctrl+Shift+Left/Right
/// on `.tab-group`).
pub fn move_group_step<T: GroupedTab>(
    tabs: &mut Vec<T>,
    active: &mut Option<usize>,
    group_id: &str,
    dir: isize,
) -> bool {
    if dir == 0 {
        return false;
    }
    let mut units: Vec<(T::Id, Option<String>)> = Vec::new();
    let mut seen = HashSet::new();
    for t in tabs.iter() {
        match t.group_id() {
            Some(gid) => {
                if seen.insert(gid.to_string()) {
                    units.push((t.tab_id(), Some(gid.to_string())));
                }
            }
            None => units.push((t.tab_id(), None)),
        }
    }
    let Some(at) = units
        .iter()
        .position(|(_, gid)| gid.as_deref() == Some(group_id))
    else {
        return false;
    };
    let before_id = if dir < 0 {
        if at == 0 {
            return false;
        }
        Some(units[at - 1].0)
    } else {
        if at + 1 >= units.len() {
            return false;
        }
        units.get(at + 2).map(|(id, _)| *id)
    };
    move_group(tabs, active, group_id, before_id)
}

/// Dissolves `group_id` while keeping all of its tabs in place.
pub fn ungroup<T: GroupedTab>(
    tabs: &mut Vec<T>,
    groups: &mut Vec<TabGroup>,
    active: &mut Option<usize>,
    group_id: &str,
) -> bool {
    let mut touched = false;
    for t in tabs.iter_mut() {
        if t.group_id() == Some(group_id) {
            t.set_group_id(None);
            touched = true;
        }
    }
    if groups.iter().any(|g| g.id == group_id) {
        touched = true;
    }
    normalize_groups(tabs, groups, active);
    touched
}

#[derive(Clone, Debug, PartialEq)]
pub struct StripItem<Id> {
    pub tab_id: Option<Id>,
    pub group_id: Option<String>,
    pub header: bool,
    pub collapsed: bool,
    pub first_tab_id: Option<Id>,
    pub left: f32,
    pub right: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DropTarget<Id> {
    pub before_id: Option<Id>,
    pub into_group: Option<String>,
    pub indicator_x: Option<f32>,
}

/// Computes where a dragged tab lands (`tab-groups.js::dropTarget`):
/// - Over a group chip -> end of that group (`into_group = Some(...)`).
/// - Between/over tabs of a group -> into that group at that position.
/// - In a gap at a group's edge -> keeps `own` group so a small nudge does not
///   drop a tab out of its group.
pub fn drop_target<Id: Copy + Eq>(
    items: &[StripItem<Id>],
    x: f32,
    own: Option<&str>,
) -> DropTarget<Id> {
    let hovered = items.iter().find(|i| x >= i.left && x <= i.right);
    let at = items.iter().position(|i| x < (i.left + i.right) * 0.5);
    let next = at.and_then(|ix| items.get(ix));
    let prev = match at {
        Some(ix) => ix.checked_sub(1).and_then(|p| items.get(p)),
        None => items.last(),
    };

    if let Some(h) = hovered {
        if h.header {
            return DropTarget {
                before_id: None,
                into_group: h.group_id.clone(),
                indicator_x: None,
            };
        }
    }

    let before_id = next.and_then(|n| if n.header { n.first_tab_id } else { n.tab_id });
    let prev_group = prev
        .filter(|p| !(p.header && p.collapsed))
        .and_then(|p| p.group_id.as_deref());
    let next_group = next.filter(|n| !n.header).and_then(|n| n.group_id.as_deref());

    let into_group = if prev_group.is_some() && prev_group == next_group {
        prev_group.map(str::to_owned)
    } else if let Some(h) = hovered {
        h.group_id.clone()
    } else if let Some(own_gid) = own {
        if prev_group == Some(own_gid) || next_group == Some(own_gid) {
            Some(own_gid.to_owned())
        } else {
            None
        }
    } else {
        None
    };

    let indicator_x = if let Some(ref gid) = into_group {
        let members: Vec<&StripItem<Id>> = items
            .iter()
            .filter(|i| !i.header && i.group_id.as_deref() == Some(gid.as_str()))
            .collect();
        if let Some(bid) = before_id {
            if let Some(m) = members.iter().find(|i| i.tab_id == Some(bid)) {
                Some(m.left)
            } else {
                members.last().map(|m| m.right)
            }
        } else {
            members.last().map(|m| m.right)
        }
    } else if let Some(n) = next {
        Some(n.left)
    } else {
        items.last().map(|i| i.right)
    };

    DropTarget {
        before_id,
        into_group,
        indicator_x,
    }
}

/// Computes the insertion target (`before_id`, `indicator_x`) when dragging a
/// group chip across the tab strip (`tab-bar.js::paint` for `groupId`).
/// `items` excludes the dragged group's chip and member tabs.
pub fn group_drop_target<Id: Copy + Eq>(items: &[StripItem<Id>], x: f32) -> (Option<Id>, Option<f32>) {
    if items.is_empty() {
        return (None, None);
    }
    // Group units: each contiguous group (header + its visible tabs) or each
    // ungrouped tab forms one atomic drop unit so the indicator never sits
    // inside another group.
    let mut units: Vec<(Option<Id>, f32, f32)> = Vec::new();
    let mut i = 0;
    while i < items.len() {
        if items[i].header {
            let gid = items[i].group_id.as_deref();
            let first = items[i].first_tab_id;
            let left = items[i].left;
            let mut right = items[i].right;
            i += 1;
            while i < items.len() && !items[i].header && items[i].group_id.as_deref() == gid {
                right = items[i].right;
                i += 1;
            }
            units.push((first, left, right));
        } else {
            units.push((items[i].tab_id, items[i].left, items[i].right));
            i += 1;
        }
    }
    for &(first_id, left, right) in &units {
        if x < (left + right) * 0.5 {
            return (first_id, Some(left));
        }
    }
    (None, units.last().map(|&(_, _, right)| right))
}

/// Chooses the next active tab index after removing the tab that was at
/// `closed_ix` (in `closed_group`) from `tabs`.
///
/// When the closed tab belonged to a group that still has tabs, stays in
/// that group (preferring its right neighbour at `closed_ix`, then its left
/// neighbour at `closed_ix - 1`, or the group's last remaining tab). Once
/// the group has no tabs left, or for an ungrouped tab, falls back to the
/// standard strip neighbour (`closed_ix.min(tabs.len() - 1)`).
pub fn next_active_after_close<T: GroupedTab>(
    tabs: &[T],
    closed_ix: usize,
    closed_group: Option<&str>,
) -> Option<usize> {
    if tabs.is_empty() {
        return None;
    }
    if let Some(gid) = closed_group {
        if tabs.get(closed_ix).and_then(GroupedTab::group_id) == Some(gid) {
            return Some(closed_ix);
        }
        if let Some(left) = closed_ix.checked_sub(1)
            && tabs.get(left).and_then(GroupedTab::group_id) == Some(gid)
        {
            return Some(left);
        }
        if let Some(last) = tabs.iter().rposition(|t| t.group_id() == Some(gid)) {
            return Some(last);
        }
    }
    Some(closed_ix.min(tabs.len() - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct FakeTab {
        id: usize,
        group: Option<String>,
    }

    impl GroupedTab for FakeTab {
        type Id = usize;
        fn tab_id(&self) -> usize {
            self.id
        }
        fn group_id(&self) -> Option<&str> {
            self.group.as_deref()
        }
        fn set_group_id(&mut self, group_id: Option<String>) {
            self.group = group_id;
        }
    }

    fn t(id: usize, group: Option<&str>) -> FakeTab {
        FakeTab {
            id,
            group: group.map(str::to_owned),
        }
    }

    fn g(id: &str, name: &str, color: GroupColor, collapsed: bool) -> TabGroup {
        TabGroup {
            id: id.into(),
            name: name.into(),
            color,
            collapsed,
        }
    }

    #[test]
    fn normalize_prunes_empty_trims_names_and_makes_groups_contiguous() {
        let mut tabs = vec![
            t(1, Some("g1")),
            t(2, None),
            t(3, Some("missing")),
            t(4, Some("g1")),
            t(5, Some("g2")),
        ];
        let mut groups = vec![
            g("g1", "   ", GroupColor::Blue, false),
            g("g1", "dup", GroupColor::Rose, true),
            g("empty", "Unused", GroupColor::Amber, false),
            g("g2", &"a".repeat(60), GroupColor::Violet, true),
        ];
        let mut active = Some(3); // tab id 4

        normalize_groups(&mut tabs, &mut groups, &mut active);

        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, DEFAULT_NAME);
        assert_eq!(groups[0].color, GroupColor::Blue);
        assert_eq!(groups[1].name.chars().count(), MAX_NAME_CHARS);
        assert_eq!(
            tabs.iter().map(|x| (x.id, x.group.as_deref())).collect::<Vec<_>>(),
            vec![
                (1, Some("g1")),
                (4, Some("g1")),
                (2, None),
                (3, None),
                (5, Some("g2")),
            ]
        );
        assert_eq!(active, Some(1));
    }

    #[test]
    fn normalize_caps_at_max_groups() {
        let mut tabs = Vec::new();
        let mut groups = Vec::new();
        for i in 0..105 {
            let gid = format!("g{i}");
            tabs.push(t(i, Some(&gid)));
            groups.push(g(&gid, &gid, GroupColor::Green, false));
        }
        let mut active = Some(104);
        normalize_groups(&mut tabs, &mut groups, &mut active);
        assert_eq!(groups.len(), MAX_GROUPS);
        assert_eq!(tabs[104].group, None);
        assert_eq!(active, Some(104));
    }

    #[test]
    fn assign_and_ungroup_keep_tabs_and_correct_positions() {
        let mut tabs = vec![t(1, Some("g1")), t(2, Some("g1")), t(3, None)];
        let mut groups = vec![g("g1", "One", GroupColor::Green, true)];
        let mut active = Some(2);

        // Assigning tab 3 into collapsed group g1 expands it and places tab 3 at its end.
        assert!(assign_tab_to_group(&mut tabs, &mut groups, &mut active, 3, Some("g1".into())));
        assert!(!groups[0].collapsed);
        assert_eq!(tabs.iter().map(|x| x.id).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(active, Some(2));

        // Removing tab 1 from g1 places it after g1's remaining tabs.
        assert!(assign_tab_to_group(&mut tabs, &mut groups, &mut active, 1, None));
        assert_eq!(
            tabs.iter().map(|x| (x.id, x.group.as_deref())).collect::<Vec<_>>(),
            vec![(2, Some("g1")), (3, Some("g1")), (1, None)]
        );
        assert_eq!(active, Some(1));

        // Ungrouping keeps all tabs in order.
        assert!(ungroup(&mut tabs, &mut groups, &mut active, "g1"));
        assert!(groups.is_empty());
        assert_eq!(
            tabs.iter().map(|x| (x.id, x.group.as_deref())).collect::<Vec<_>>(),
            vec![(2, None), (3, None), (1, None)]
        );
    }

    #[test]
    fn move_group_never_splits_adjacent_group() {
        let mut tabs = vec![
            t(1, Some("g1")),
            t(2, Some("g1")),
            t(3, Some("g2")),
            t(4, Some("g2")),
            t(5, None),
        ];
        let mut active = Some(0);

        // Moving g1 before tab 4 (middle of g2) snaps before g2 (tab 3) -> no-op.
        assert!(!move_group(&mut tabs, &mut active, "g1", Some(4)));

        // Moving g2 before tab 1 moves both tabs 3,4 before tab 1.
        assert!(move_group(&mut tabs, &mut active, "g2", Some(1)));
        assert_eq!(tabs.iter().map(|x| x.id).collect::<Vec<_>>(), vec![3, 4, 1, 2, 5]);
        assert_eq!(active, Some(2));

        // Moving g2 to end (`None`).
        assert!(move_group(&mut tabs, &mut active, "g2", None));
        assert_eq!(tabs.iter().map(|x| x.id).collect::<Vec<_>>(), vec![1, 2, 5, 3, 4]);
        assert_eq!(active, Some(0));
    }

    #[test]
    fn insert_derived_tab_inherits_opener_group_only() {
        let mut tabs = vec![t(1, Some("g1")), t(2, Some("g1")), t(3, None)];
        let groups = vec![g("g1", "One", GroupColor::Amber, false)];
        let mut active = Some(0);

        let ix = insert_derived_tab(&mut tabs, &groups, t(4, None), Some(1), &mut active);
        assert_eq!(ix, 1);
        assert_eq!(tabs[1].group.as_deref(), Some("g1"));
        assert_eq!(tabs.iter().map(|x| x.id).collect::<Vec<_>>(), vec![1, 4, 2, 3]);

        // No opener -> ungrouped at end.
        let ix2 = insert_derived_tab(&mut tabs, &groups, t(5, None), None, &mut active);
        assert_eq!(ix2, 4);
        assert_eq!(tabs[4].group, None);
    }

    #[test]
    fn move_group_step_moves_across_ungrouped_and_group_units() {
        let mut tabs = vec![
            t(1, None),
            t(2, Some("g1")),
            t(3, Some("g1")),
            t(4, Some("g2")),
            t(5, None),
        ];
        let mut active = Some(1);

        assert!(move_group_step(&mut tabs, &mut active, "g1", -1));
        assert_eq!(tabs.iter().map(|x| x.id).collect::<Vec<_>>(), vec![2, 3, 1, 4, 5]);
        assert!(!move_group_step(&mut tabs, &mut active, "g1", -1));

        assert!(move_group_step(&mut tabs, &mut active, "g1", 1));
        assert_eq!(tabs.iter().map(|x| x.id).collect::<Vec<_>>(), vec![1, 2, 3, 4, 5]);
        assert!(move_group_step(&mut tabs, &mut active, "g1", 1));
        assert_eq!(tabs.iter().map(|x| x.id).collect::<Vec<_>>(), vec![1, 4, 2, 3, 5]);
        assert!(move_group_step(&mut tabs, &mut active, "g1", 1));
        assert_eq!(tabs.iter().map(|x| x.id).collect::<Vec<_>>(), vec![1, 4, 5, 2, 3]);
        assert!(!move_group_step(&mut tabs, &mut active, "g1", 1));
    }

    #[test]
    fn drop_target_handles_chip_hover_edges_and_outside() {
        let items = vec![
            StripItem {
                tab_id: None,
                group_id: Some("g1".into()),
                header: true,
                collapsed: false,
                first_tab_id: Some(1),
                left: 0.0,
                right: 50.0,
            },
            StripItem {
                tab_id: Some(1),
                group_id: Some("g1".into()),
                header: false,
                collapsed: false,
                first_tab_id: None,
                left: 54.0,
                right: 154.0,
            },
            StripItem {
                tab_id: Some(2),
                group_id: None,
                header: false,
                collapsed: false,
                first_tab_id: None,
                left: 158.0,
                right: 258.0,
            },
        ];

        // Over group chip -> into group at end.
        let over_chip = drop_target(&items, 25.0, None);
        assert_eq!(over_chip.into_group.as_deref(), Some("g1"));
        assert_eq!(over_chip.before_id, None);

        // In gap right after g1's last tab: own="g1" keeps g1, own=None stays ungrouped.
        let gap_own = drop_target(&items, 156.0, Some("g1"));
        assert_eq!(gap_own.into_group.as_deref(), Some("g1"));
        let gap_free = drop_target(&items, 156.0, None);
        assert_eq!(gap_free.into_group, None);

        // Over ungrouped tab -> leaves group.
        let over_free = drop_target(&items, 200.0, Some("g1"));
        assert_eq!(over_free.into_group, None);
    }

    #[test]
    fn next_active_after_close_stays_in_group_until_empty() {
        // Rightmost tab of A closed with group B to the right -> left neighbour in A.
        let after_rightmost_with_b = vec![t(1, Some("A")), t(3, Some("B")), t(4, Some("B"))];
        assert_eq!(next_active_after_close(&after_rightmost_with_b, 1, Some("A")), Some(0));

        // Rightmost tab of A closed with ungrouped tab to the right -> left neighbour in A.
        let after_rightmost_with_u = vec![t(1, Some("A")), t(3, None)];
        assert_eq!(next_active_after_close(&after_rightmost_with_u, 1, Some("A")), Some(0));

        // Middle tab of A closed -> right neighbour in A (existing neighbour rule).
        let after_middle = vec![t(1, Some("A")), t(3, Some("A")), t(4, Some("B"))];
        assert_eq!(next_active_after_close(&after_middle, 1, Some("A")), Some(1));

        // Leftmost tab of A closed -> right neighbour in A.
        let after_leftmost = vec![t(2, Some("A")), t(3, Some("B"))];
        assert_eq!(next_active_after_close(&after_leftmost, 0, Some("A")), Some(0));

        // Only tab of A closed with B to the right -> first tab of B.
        let after_only_a = vec![t(3, Some("B")), t(4, Some("B"))];
        assert_eq!(next_active_after_close(&after_only_a, 0, Some("A")), Some(0));

        // Only tab of A closed when A was rightmost -> last remaining tab.
        let after_only_rightmost_a = vec![t(1, Some("X"))];
        assert_eq!(next_active_after_close(&after_only_rightmost_a, 1, Some("A")), Some(0));

        // Ungrouped tab closed next to B -> existing neighbour rule (first tab of B).
        let after_ungrouped = vec![t(1, None), t(3, Some("B"))];
        assert_eq!(next_active_after_close(&after_ungrouped, 1, None), Some(1));

        // Empty strip -> None.
        let empty: Vec<FakeTab> = Vec::new();
        assert_eq!(next_active_after_close(&empty, 0, Some("A")), None);
    }
}
