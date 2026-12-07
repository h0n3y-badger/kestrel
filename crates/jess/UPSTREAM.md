# jess (vendored)

Kestrel's auto-mode safety model, copied from the jess repository
(`~/Projects/jess`, branch `work`, commit fab0027). That repository is the
source of truth: rules, training data, the trainer and the evaluation live
there. Change jess there, retrain if needed, then copy `crates/jess` here
again (src/, model/jess.bin, tests/) and run `cargo test -p jess`.
