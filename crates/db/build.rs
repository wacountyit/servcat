//! `sqlx::migrate!` compiles the migrations in, but cargo doesn't notice a
//! new one by itself and would go on using the old set.
fn main() {
    println!("cargo:rerun-if-changed=../../migrations");
}
