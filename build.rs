fn main() {
    // sqlx::migrate! incluye estos archivos al compilar.
    println!("cargo:rerun-if-changed=migrations");
}
