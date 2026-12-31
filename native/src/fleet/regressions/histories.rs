use super::*;

/// Interleave reports, submissions and timeouts. Check capacity, single delivery
/// and eventual completion at each step of the generated history.
#[test]
fn random_histories_never_overcommit_repeat_or_strand_work() -> Result<()> {
    struct Rng(u64);
    impl Rng {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }
    let check = |f: &Fleet, seed: u64, delivered: &HashMap<String, (String, bool)>| {
        for d in f.devices() {
            for key in ["ramFree", "diskFree"] {
                assert!(
                    n(&d[key]) >= 0.,
                    "seed {seed}: {} {key} {}",
                    d["id"],
                    d[key]
                );
            }
            assert!(n(&d["used"]) <= n(&d["cpu"]), "seed {seed}: {d}");
        }
        for j in f.jobs() {
            if let Some((device, _)) = delivered.get(&j.id) {
                assert_eq!(
                    j.placement.device, *device,
                    "seed {seed}: moved after delivery"
                );
            }
        }
    };
    for seed in 1..=20u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut f = fleet();
        let mut down = [false; 2];
        // Where each job was delivered, and whether that device finished it.
        let mut delivered: HashMap<String, (String, bool)> = HashMap::new();
        let mut time = now();
        for step in 0..120 {
            let at = rng.below(2) as usize;
            let device = ["pc", "mac"][at];
            match rng.below(9) {
                0 | 1 => {
                    let mut jobs = vec![];
                    for i in 0..=rng.below(3) {
                        let mut fields = json!({"cpu":1 + rng.below(3),"ram":1 + rng.below(3)});
                        if i > 0 && rng.below(2) == 0 {
                            fields["needs"] = json!([format!("{step}-0")]);
                        }
                        if rng.below(4) == 0 {
                            fields["timeoutMinutes"] = json!(1 + rng.below(30));
                        }
                        jobs.push(spec(&format!("{step}-{i}"), fields));
                    }
                    let _ = launch(&mut f, json!(jobs));
                }
                2 => {
                    let _ = f.repository(json!({"id":format!("r{step}"),"repoId":7,
                        "repo":"example/project","sha":"a".repeat(40),"event":"push","number":0,
                        "lanes":["first","second"]}));
                }
                3 => {
                    let ids: Vec<_> = f.workflows().iter().map(|w| w["id"].clone()).collect();
                    if !ids.is_empty() {
                        let _ = f.cancel_workflow(s(&ids[rng.below(ids.len() as u64) as usize]));
                    }
                }
                4 => {
                    time += rng.below(20 * 60_000) as i64;
                    f.expire(time)?;
                }
                5 => down[at] = !down[at],
                6 => {
                    f.set_seen(device, 0);
                    f.expire(time)?;
                }
                _ => {
                    let mut runs = json!({});
                    for (id, (owner, done)) in &mut delivered {
                        if owner == device && !*done && rng.below(2) == 0 {
                            runs[id] = json!({"exit":rng.below(2)});
                            *done = true;
                        }
                    }
                    let mut fields = json!({"runs":runs});
                    if down[at] {
                        fields["linuxError"] = json!("down");
                    }
                    let offer = heartbeat(&mut f, device, fields);
                    for j in arr(&offer["jobs"]) {
                        let id = s(&j["id"]).to_owned();
                        if down[at] && !delivered.contains_key(&id) {
                            assert!(
                                !Job::from_json(j)?.needs_containers(),
                                "seed {seed}: engine down"
                            );
                        }
                        let (owner, _) = delivered
                            .entry(id)
                            .or_insert_with(|| (device.into(), false));
                        assert_eq!(owner, device, "seed {seed}: delivered twice");
                    }
                }
            }
            check(&f, seed, &delivered);
        }
        // Both devices come back, finish what they are given, and time passes.
        for _ in 0..400 {
            if f.jobs().iter().all(|j| j.state.ended.is_some()) {
                break;
            }
            for device in ["pc", "mac"] {
                let offer = heartbeat(&mut f, device, json!({}));
                let mut runs = json!({});
                for j in arr(&offer["jobs"]) {
                    runs[s(&j["id"])] = json!({"exit":0});
                }
                heartbeat(&mut f, device, json!({"runs":runs}));
            }
            check(&f, seed, &delivered);
        }
        for j in f.jobs() {
            assert!(j.state.ended.is_some(), "seed {seed}: stranded {j:?}");
        }
        assert!(
            f.workflows().iter().all(|w| truth(&w["ended"])),
            "seed {seed}"
        );
    }
    Ok(())
}
