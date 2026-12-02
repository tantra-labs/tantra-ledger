//! Shared constraint preparation and projection (plan 0007 / gap 0023, and the
//! gap 0024 dedup of the single- and multi-period bound derivation).
//!
//! [`prepare_constraints`] turns the declarative [`Constraint`] list into an
//! ordered per-instrument weight box plus a list of group (sector / industry /
//! underlying) sum bounds. [`project_group_box_simplex`] projects a vector onto
//! the bounded simplex *intersected* with every group slab:
//!
//! - **No groups**: bit-identical to [`project_box_simplex`].
//! - **Disjoint groups** (the common sector-cap case — every instrument in at
//!   most one group): an *exact* nested water-fill. By the KKT conditions the
//!   projection is `wᵢ = clamp(xᵢ − λ − μ_{g(i)}, minᵢ, maxᵢ)`; for a fixed
//!   outer `λ` each group's sum is its unconstrained box sum clamped into the
//!   group slab, so one bisection on `λ` fixes every group's target sum, and
//!   each group is then water-filled to that target independently. Cost is
//!   two bisections, not an iterative loop.
//! - **Overlapping groups** (e.g. sector *and* market-cap caps on the same
//!   names): Dykstra's alternating projections (at most 2000 deterministic
//!   sweeps). It always ends on the box-simplex step, so the result sums to 1
//!   and lies in the box exactly; group bounds hold to within
//!   [`GROUP_TOLERANCE`].

use rust_decimal::Decimal;

use super::{
    AllocationError, Constraint, InstrumentId, clamp_weight, project_box_simplex, water_fill,
};

/// Guaranteed absolute tolerance on group bounds after projection: `1e-9`.
pub const GROUP_TOLERANCE: Decimal = Decimal::from_parts(1, 0, 0, false, 9);

/// Early-stop tolerance of the Dykstra loop (tighter than the guarantee).
const GROUP_STOP: Decimal = Decimal::from_parts(1, 0, 0, false, 10);

/// Maximum number of Dykstra sweeps (deterministic).
const MAX_SWEEPS: usize = 2000;

/// A resolved group bound: `min ≤ Σ_{i∈members} wᵢ ≤ max`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupBound {
    /// Group label (sector, industry, asset class, underlying).
    pub name: String,
    /// Sorted universe indices of the group's members.
    pub members: Vec<usize>,
    /// Minimum summed weight.
    pub min: Decimal,
    /// Maximum summed weight.
    pub max: Decimal,
}

/// Per-instrument box plus group bounds, resolved against a universe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedConstraints {
    /// `(min, max)` weight bound per instrument (defaults `(0, 1)`).
    pub bounds: Vec<(Decimal, Decimal)>,
    /// Group bounds in constraint order.
    pub groups: Vec<GroupBound>,
}

/// Resolves `constraints` against the ordered `instruments` universe.
pub fn prepare_constraints(
    constraints: &[Constraint],
    instruments: &[InstrumentId],
) -> Result<PreparedConstraints, AllocationError> {
    if instruments.is_empty() {
        return Err(AllocationError::InvalidArgument(
            "instrument universe is empty".into(),
        ));
    }
    let n = instruments.len();
    let index_of = |instrument: &InstrumentId| -> Result<usize, AllocationError> {
        instruments
            .iter()
            .position(|id| id == instrument)
            .ok_or_else(|| {
                AllocationError::InvalidArgument(format!(
                    "constraint references instrument {instrument} which is not in the universe"
                ))
            })
    };

    let mut min = vec![Decimal::ZERO; n];
    let mut max = vec![Decimal::ONE; n];
    // Pass 1: per-instrument boxes.
    for constraint in constraints {
        if let Constraint::WeightBounds {
            instrument,
            min: lo,
            max: hi,
        } = constraint
        {
            let idx = index_of(instrument)?;
            if lo > hi {
                return Err(AllocationError::InfeasibleConstraints(format!(
                    "weight bounds for {instrument}: min {lo} > max {hi}"
                )));
            }
            min[idx] = *lo;
            max[idx] = *hi;
        }
    }
    if min.iter().copied().sum::<Decimal>() > Decimal::ONE {
        return Err(AllocationError::InfeasibleConstraints(
            "sum of minimum weight bounds exceeds 1".into(),
        ));
    }
    if max.iter().copied().sum::<Decimal>() < Decimal::ONE {
        return Err(AllocationError::InfeasibleConstraints(
            "sum of maximum weight bounds is below 1".into(),
        ));
    }

    // Pass 2: group bounds, checked against the final boxes.
    let mut groups = Vec::new();
    for constraint in constraints {
        if let Constraint::GroupBounds {
            group_name,
            members,
            min: lo,
            max: hi,
        } = constraint
        {
            if members.is_empty() {
                return Err(AllocationError::InvalidArgument(format!(
                    "group {group_name} has no members"
                )));
            }
            let mut idxs = Vec::with_capacity(members.len());
            for member in members {
                idxs.push(index_of(member)?);
            }
            idxs.sort_unstable();
            idxs.dedup();
            if lo > hi {
                return Err(AllocationError::InfeasibleConstraints(format!(
                    "group bounds for {group_name}: min {lo} > max {hi}"
                )));
            }
            let box_min: Decimal = idxs.iter().map(|&i| min[i]).sum();
            let box_max: Decimal = idxs.iter().map(|&i| max[i]).sum();
            let total_min: Decimal = min.iter().copied().sum();
            let total_max: Decimal = max.iter().copied().sum();
            // The rest of the book must be able to absorb the remainder.
            let others_min = total_min - box_min;
            let others_max = total_max - box_max;
            if *lo > box_max
                || *hi < box_min
                || *hi + others_max < Decimal::ONE
                || *lo + others_min > Decimal::ONE
            {
                return Err(AllocationError::InfeasibleConstraints(format!(
                    "group {group_name} bounds are incompatible with member weight bounds"
                )));
            }
            groups.push(GroupBound {
                name: group_name.clone(),
                members: idxs,
                min: *lo,
                max: *hi,
            });
        }
    }

    // Disjoint groups admit an exact feasibility test: every group contributes
    // a sum in `[max(box_min, g.min), min(box_max, g.max)]` and every
    // ungrouped instrument a weight in its box; 1 must lie in the total range.
    if groups_disjoint(&groups, n) {
        let mut grouped = vec![false; n];
        let mut lo_total = Decimal::ZERO;
        let mut hi_total = Decimal::ZERO;
        for g in &groups {
            let box_min: Decimal = g.members.iter().map(|&i| min[i]).sum();
            let box_max: Decimal = g.members.iter().map(|&i| max[i]).sum();
            lo_total += box_min.max(g.min);
            hi_total += box_max.min(g.max);
            for &i in &g.members {
                grouped[i] = true;
            }
        }
        for i in (0..n).filter(|&i| !grouped[i]) {
            lo_total += min[i];
            hi_total += max[i];
        }
        if lo_total > Decimal::ONE || hi_total < Decimal::ONE {
            return Err(AllocationError::InfeasibleConstraints(
                "group bounds are jointly infeasible: no fully invested book satisfies every group"
                    .into(),
            ));
        }
    }

    let prepared = PreparedConstraints {
        bounds: min.into_iter().zip(max).collect(),
        groups,
    };

    // Overlapping groups have no closed-form feasibility test (it is an LP), and
    // pairwise checks miss joint infeasibility — e.g. {A,B} ≤ 0.3 and
    // {B,C} ≤ 0.3 over {A,B,C} needs 1 + w_B ≤ 0.6. Probe instead: Dykstra
    // from the uniform book converges to a feasible point whenever one exists,
    // so a probe that ends outside the groups means the set is (numerically)
    // empty. Fail closed rather than return weights that silently break a cap.
    if !prepared.groups.is_empty() && !groups_disjoint(&prepared.groups, n) {
        let uniform = vec![Decimal::ONE / Decimal::from(n); n];
        let probe = project_dykstra(&uniform, &prepared);
        if !satisfies(&probe, &prepared, GROUP_TOLERANCE) {
            return Err(AllocationError::InfeasibleConstraints(
                "overlapping group bounds are jointly infeasible: no fully invested book satisfies every group"
                    .into(),
            ));
        }
    }

    Ok(prepared)
}

/// True when `weights` lie in the box and every group sum is within its
/// bounds, each with absolute slack `tol`.
pub fn satisfies(weights: &[Decimal], prepared: &PreparedConstraints, tol: Decimal) -> bool {
    let in_box = weights
        .iter()
        .zip(&prepared.bounds)
        .all(|(w, (lo, hi))| *w >= *lo - tol && *w <= *hi + tol);
    in_box && groups_satisfied(weights, &prepared.groups, tol)
}

fn group_sum(weights: &[Decimal], group: &GroupBound) -> Decimal {
    group.members.iter().map(|&i| weights[i]).sum()
}

fn groups_satisfied(weights: &[Decimal], groups: &[GroupBound], tol: Decimal) -> bool {
    groups.iter().all(|g| {
        let s = group_sum(weights, g);
        s >= g.min - tol && s <= g.max + tol
    })
}

/// Euclidean projection of `y` onto the slab `min ≤ Σ_{i∈group} yᵢ ≤ max`.
fn project_slab(y: &mut [Decimal], group: &GroupBound) {
    let s = group_sum(y, group);
    let shift = if s > group.max {
        group.max - s
    } else if s < group.min {
        group.min - s
    } else {
        return;
    };
    let per = shift / Decimal::from(group.members.len());
    for &i in &group.members {
        y[i] += per;
    }
}

/// True when no instrument belongs to more than one group.
fn groups_disjoint(groups: &[GroupBound], n: usize) -> bool {
    let mut seen = vec![false; n];
    for g in groups {
        for &i in &g.members {
            if seen[i] {
                return false;
            }
            seen[i] = true;
        }
    }
    true
}

/// Projects `x` onto `{ Σw = 1, box } ∩ { every group slab }`. With no groups
/// this is exactly [`project_box_simplex`]; disjoint groups are projected
/// exactly by a nested water-fill; overlapping groups fall back to Dykstra's
/// alternating projections. The result always sums to 1 (within `1e-9`) and
/// lies in the box; group bounds hold to within [`GROUP_TOLERANCE`].
///
/// Requires `prepared` to come from [`prepare_constraints`] (feasibility).
pub fn project_group_box_simplex(x: &[Decimal], prepared: &PreparedConstraints) -> Vec<Decimal> {
    debug_assert_eq!(x.len(), prepared.bounds.len());
    if prepared.groups.is_empty() {
        return project_box_simplex(x, &prepared.bounds);
    }
    if groups_disjoint(&prepared.groups, x.len()) {
        return project_disjoint_groups(x, prepared);
    }
    project_dykstra(x, prepared)
}

/// Exact projection for disjoint groups (see the module docs).
fn project_disjoint_groups(x: &[Decimal], prepared: &PreparedConstraints) -> Vec<Decimal> {
    let bounds = &prepared.bounds;
    let n = x.len();
    let mut grouped = vec![false; n];
    for g in &prepared.groups {
        for &i in &g.members {
            grouped[i] = true;
        }
    }
    let ungrouped: Vec<usize> = (0..n).filter(|&i| !grouped[i]).collect();

    // Group target sum at outer shift `lambda`: the unconstrained box sum,
    // clamped into the slab.
    let group_target = |g: &GroupBound, lambda: Decimal| -> Decimal {
        let s: Decimal = g
            .members
            .iter()
            .map(|&i| clamp_weight(x[i] - lambda, bounds[i].0, bounds[i].1))
            .sum();
        clamp_weight(s, g.min, g.max)
    };
    let total = |lambda: Decimal| -> Decimal {
        let free: Decimal = ungrouped
            .iter()
            .map(|&i| clamp_weight(x[i] - lambda, bounds[i].0, bounds[i].1))
            .sum();
        free + prepared
            .groups
            .iter()
            .map(|g| group_target(g, lambda))
            .sum::<Decimal>()
    };

    // Same bracket as the plain water-fill: every term pinned high at `lo`,
    // pinned low at `hi`; `total` is non-increasing in `lambda`.
    let mut lo = Decimal::MAX;
    let mut hi = Decimal::NEGATIVE_ONE * Decimal::MAX;
    for (xi, (min, max)) in x.iter().zip(bounds) {
        lo = lo.min(*xi - *max);
        hi = hi.max(*xi - *min);
    }
    for _ in 0..96 {
        let mid = (lo + hi) / Decimal::TWO;
        if total(mid) > Decimal::ONE {
            lo = mid;
        } else {
            hi = mid;
        }
    }

    let mut out = vec![Decimal::ZERO; n];
    for &i in &ungrouped {
        out[i] = clamp_weight(x[i] - hi, bounds[i].0, bounds[i].1);
    }
    for g in &prepared.groups {
        let target = group_target(g, hi);
        let xs: Vec<Decimal> = g.members.iter().map(|&i| x[i]).collect();
        let bs: Vec<(Decimal, Decimal)> = g.members.iter().map(|&i| bounds[i]).collect();
        for (&i, w) in g.members.iter().zip(water_fill(&xs, &bs, target)) {
            out[i] = w;
        }
    }
    out
}

/// Dykstra's alternating projections for overlapping groups.
fn project_dykstra(x: &[Decimal], prepared: &PreparedConstraints) -> Vec<Decimal> {
    let n = x.len();
    let mut cur: Vec<Decimal> = x.to_vec();
    let mut slab_corr: Vec<Vec<Decimal>> = vec![vec![Decimal::ZERO; n]; prepared.groups.len()];
    let mut simplex_corr = vec![Decimal::ZERO; n];

    for _ in 0..MAX_SWEEPS {
        for (group, corr) in prepared.groups.iter().zip(slab_corr.iter_mut()) {
            let y: Vec<Decimal> = cur.iter().zip(corr.iter()).map(|(c, p)| *c + *p).collect();
            let mut proj = y.clone();
            project_slab(&mut proj, group);
            for i in 0..n {
                corr[i] = y[i] - proj[i];
            }
            cur = proj;
        }
        let y: Vec<Decimal> = cur
            .iter()
            .zip(&simplex_corr)
            .map(|(c, p)| *c + *p)
            .collect();
        let proj = project_box_simplex(&y, &prepared.bounds);
        for i in 0..n {
            simplex_corr[i] = y[i] - proj[i];
        }
        cur = proj;
        if groups_satisfied(&cur, &prepared.groups, GROUP_STOP) {
            break;
        }
    }
    cur
}
