use crate::stableswap::tests::default_pegs;
use crate::stableswap::types::AssetReserve;
use crate::stableswap::*;
use crate::types::Balance;
use sp_arithmetic::Permill;

const ONE: Balance = 1_000_000_000_000_000_000;

fn reserves(amounts: &[Balance]) -> Vec<AssetReserve> {
	amounts.iter().map(|v| AssetReserve::new(*v, 18)).collect()
}

#[test]
fn calculate_d_should_fail_when_not_converged() {
	let r = reserves(&[49_153_044_504_129_593_344, 361, 83]);
	let pegs = default_pegs(3);

	assert_eq!(calculate_d::<MAX_D_ITERATIONS>(&r, 100, &pegs), None);
	assert_eq!(calculate_d::<255>(&r, 100, &pegs), Some(875_069_985_124));
}

#[test]
fn calculate_shares_should_fail_when_updated_d_not_converged() {
	let initial = reserves(&[7, 353, 4, 61, 1_620_952_639]);
	let updated = reserves(&[7, 353, 4, 61, 81_047_631_950]);
	let pegs = default_pegs(5);
	let issuance = calculate_d::<MAX_D_ITERATIONS>(&initial, 2, &pegs).unwrap();

	assert_eq!(
		calculate_shares::<MAX_D_ITERATIONS>(&initial, &updated, 2, issuance, Permill::zero(), &pegs),
		None
	);
	assert!(calculate_shares::<255>(&initial, &updated, 2, issuance, Permill::zero(), &pegs).is_some());
}

#[test]
fn calculate_out_given_in_should_fail_when_y_not_converged() {
	let r = reserves(&[1_000 * ONE, 1_000 * ONE]);
	let pegs = default_pegs(2);

	assert_eq!(
		calculate_out_given_in::<MAX_D_ITERATIONS, 2>(&r, 0, 1, 100 * ONE, 100, &pegs),
		None
	);
	assert!(calculate_out_given_in::<MAX_D_ITERATIONS, MAX_Y_ITERATIONS>(&r, 0, 1, 100 * ONE, 100, &pegs).is_some());
}
