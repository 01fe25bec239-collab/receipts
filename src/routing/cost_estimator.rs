//! Finite-horizon cost and conservative plan ceiling. Prices are all in the
//! same caller-supplied monetary unit as the budget.
use crate::{EstimatedCostClass, registry::Observation};

#[derive(Debug, Clone, PartialEq)]
pub struct CostPlan {
    pub request_sha256: String,
    pub implementation: Option<f64>,
    pub review: Option<f64>,
    pub repair: Option<f64>,
    pub escalation: Option<f64>,
    pub cost_class: EstimatedCostClass,
    /// Redacted quote evidence. Includes the basis for each modeled charge.
    pub observation: Observation,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CostEstimate {
    pub implementation: Option<f64>,
    pub review: Option<f64>,
    pub repair: Option<f64>,
    pub expected: Option<f64>,
    pub ceiling: Option<f64>,
}

pub(crate) fn amount(n: f64) -> bool {
    n.is_finite() && n >= 0.0
}

pub(crate) fn estimate(
    plan: Option<&CostPlan>,
    rejection: Option<f64>,
    max_repairs: u8,
) -> CostEstimate {
    let implementation = plan.and_then(|p| p.implementation.filter(|n| amount(*n)));
    let review = plan.and_then(|p| p.review.filter(|n| amount(*n)));
    let repair = plan.and_then(|p| p.repair.filter(|n| amount(*n)));
    let escalation = plan.and_then(|p| p.escalation.filter(|n| amount(*n)));
    let total = |p: f64| {
        let review = review?;
        let mut sum = implementation? + review;
        if p > 0.0 {
            let mut joint = p;
            if max_repairs > 0 {
                let round = repair? + review;
                for _ in 0..max_repairs {
                    sum += joint * round;
                    joint *= p;
                }
            }
            sum += joint * escalation?;
        }
        amount(sum).then_some(sum)
    };
    let ceiling = (|| {
        let review = review?;
        let repairs = if max_repairs == 0 { 0.0 } else { repair? };
        let charges = [implementation?, review, escalation?]
            .into_iter()
            .chain(std::iter::repeat_n([repairs, review], usize::from(max_repairs)).flatten());
        upper_sum(charges)
    })();
    CostEstimate {
        implementation,
        review,
        repair,
        expected: ceiling.and_then(|_| rejection.and_then(total)),
        ceiling,
    }
}

/// Sum nonnegative finite binary64 charges exactly in units of 2^-1074, then
/// round up once. 33 limbs cover even u8::MAX repairs at the largest price.
fn upper_sum(charges: impl Iterator<Item = f64>) -> Option<f64> {
    let mut limbs = [0_u64; 33];
    for charge in charges {
        let bits = charge.to_bits();
        let exponent = ((bits >> 52) & 0x7ff) as usize;
        let fraction = bits & ((1 << 52) - 1);
        let mantissa = fraction | (u64::from(exponent != 0) << 52);
        let shift = exponent.saturating_sub(1);
        let mut carry = u128::from(mantissa) << (shift % 64);
        for limb in &mut limbs[shift / 64..] {
            if carry == 0 {
                break;
            }
            carry += u128::from(*limb);
            *limb = carry as u64;
            carry >>= 64;
        }
    }
    let Some(high) = limbs.iter().rposition(|&limb| limb != 0) else {
        return Some(0.0);
    };
    let highest_bit = high * 64 + (63 - limbs[high].leading_zeros()) as usize;
    if highest_bit < 52 {
        return Some(f64::from_bits(limbs[0]));
    }
    let shift = highest_bit - 52;
    if shift >= 2046 {
        return None;
    }
    let (word, offset) = (shift / 64, shift % 64);
    let window = (u128::from(limbs[word + 1]) << 64) | u128::from(limbs[word]);
    let mantissa = (window >> offset) as u64;
    let discarded =
        limbs[..word].iter().any(|&limb| limb != 0) || (limbs[word] & ((1_u64 << offset) - 1)) != 0;
    // The implicit leading bit supplies one unit of the encoded exponent.
    let bits = (shift as u64) << 52;
    let ceiling = f64::from_bits(bits + mantissa + u64::from(discarded));
    ceiling.is_finite().then_some(ceiling)
}

#[cfg(test)]
mod tests {
    use super::upper_sum;

    #[test]
    fn ceiling_rounds_exact_binary_sum_up_once() {
        let large = (1_u64 << 53) as f64;
        let subnormal = f64::from_bits(1);
        for (charges, expected) in [
            (vec![0.0, -0.0], Some(0.0)),
            (vec![1.0, 0.125, 0.25], Some(1.375)),
            (vec![large, 1.0], Some(large.next_up())),
            (vec![large, 1.0, 1.0], Some(large.next_up())),
            (vec![0.75, subnormal], Some(0.75_f64.next_up())),
            (vec![subnormal, subnormal], Some(f64::from_bits(2))),
            (
                vec![f64::MIN_POSITIVE, subnormal],
                Some(f64::MIN_POSITIVE.next_up()),
            ),
            (vec![f64::MAX, 0.0], Some(f64::MAX)),
            (vec![f64::MAX, subnormal], None),
            (vec![f64::MAX, f64::MAX], None),
        ] {
            let reverse = charges.iter().copied().rev();
            assert_eq!(upper_sum(reverse), expected);
            assert_eq!(upper_sum(charges.into_iter()), expected);
        }
    }
}
