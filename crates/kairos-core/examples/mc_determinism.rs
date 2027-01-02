//! Command-line proof of Monte Carlo determinism.
//!
//! Runs `monte_carlo` twice with the same seed and input, serialises
//! each result, and prints the hex bytes. Two identical lines = passing
//! the PHASE2 exit criterion 4 on this machine. Running the same binary
//! on another machine and diffing the output proves the cross-machine
//! half.
//!
//! Usage: `cargo run -p kairos-core --example mc_determinism`

use kairos_core::sim::{monte_carlo, LatencyModel};
use kairos_core::Side;
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

fn main() {
    let slot: Vec<(Decimal, Decimal, Decimal, Decimal)> = vec![
        (dec!(1.0000), dec!(1.0010), dec!(0.9995), dec!(1.0005)),
        (dec!(1.0000), dec!(1.0003), dec!(0.9990), dec!(0.9998)),
        (dec!(1.0000), dec!(1.0005), dec!(0.9997), dec!(1.0001)),
    ];
    let pool = vec![slot; 30];
    for _ in 0..2 {
        let r = monte_carlo(
            &pool,
            dec!(3677),
            dec!(3670),
            dec!(3690),
            Side::Buy,
            20,
            500,
            19,
            LatencyModel::spec_defaults(),
        );
        let bytes = serde_json::to_vec(&r).unwrap();
        for b in bytes {
            print!("{b:02x}");
        }
        println!();
    }
}
