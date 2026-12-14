// The process-wide counters of the attach hooks (`any_replay_counts`, the
// sign store bytes) are not asserted here. Tests in this binary run in
// parallel, and the count stays above 0 while any marked Simulation lives.
// Those checks live in their own binaries: `attach_no_alloc` has one test,
// and `attach_sign_store` runs under the test lock.
mod simulation;
