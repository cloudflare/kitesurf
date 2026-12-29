use super::*;

fn stream(seed: u64) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    (0..8).flat_map(|_| rng.next_u64().to_le_bytes()).collect()
}

#[test]
fn growth_fuzz_runs_sixty_four_seeds() {
    for seed in 1..=64u64 {
        fuzz_growth(&stream(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15)));
    }
}

#[test]
fn growth_check_reports_exponential_work() {
    let samples: Vec<_> = [4usize, 8, 16].iter().map(|&n| (n, 1usize << n)).collect();
    assert!(check_samples(&samples).is_err());
}
