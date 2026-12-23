mod fixtures;

#[test]
fn exp_matches_the_jvm() {
    let text = match std::env::var("PARITY_EXP_FILE") {
        Ok(path) => std::fs::read_to_string(path).unwrap(),
        Err(_) => fixtures::read("math/exp.txt"),
    };
    let (mut count, mut wrong) = (0, Vec::new());
    for line in text.lines() {
        let (x, java) = line.split_once(' ').unwrap();
        let x = f64::from_bits(u64::from_str_radix(x, 16).unwrap());
        let java = f64::from_bits(u64::from_str_radix(java, 16).unwrap());
        let ours = agora_core::jmath::exp(x);
        if !(java.is_nan() && ours.is_nan() || java.to_bits() == ours.to_bits()) {
            wrong.push((x, java, ours));
        }
        count += 1;
    }
    assert!(count > 1000);
    assert!(
        wrong.is_empty(),
        "{} of {count} differ, first {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(5)]
    );
}
