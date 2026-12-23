mod fixtures;

use agora_core::jmath::JavaExp;

/// `override_path` points at a larger sample file in the same format.
fn check(java: JavaExp, fixture: &str, override_path: &str) {
    let text = match std::env::var(override_path) {
        Ok(path) => std::fs::read_to_string(path).unwrap(),
        Err(_) => fixtures::read(fixture),
    };
    let (mut count, mut wrong) = (0, Vec::new());
    for line in text.lines() {
        let (x, expected) = line.split_once(' ').unwrap();
        let x = f64::from_bits(u64::from_str_radix(x, 16).unwrap());
        let expected = f64::from_bits(u64::from_str_radix(expected, 16).unwrap());
        let ours = java.exp(x);
        if !(expected.is_nan() && ours.is_nan() || expected.to_bits() == ours.to_bits()) {
            wrong.push((x, expected, ours));
        }
        count += 1;
    }
    assert!(count > 1000);
    assert!(
        wrong.is_empty(),
        "{java:?}: {} of {count} differ, first {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(5)]
    );
}

#[test]
fn aarch64_exp_matches_the_jvm() {
    check(
        JavaExp::Aarch64,
        "math/exp-aarch64.txt",
        "PARITY_EXP_AARCH64_FILE",
    );
}

#[test]
fn x86_64_exp_matches_the_jvm() {
    check(JavaExp::X86_64, "math/exp.txt", "PARITY_EXP_FILE");
}
