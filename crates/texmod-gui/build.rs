fn main() {
    // Only compile the slint UI when the `gui` feature is enabled.
    if std::env::var_os("CARGO_FEATURE_GUI").is_some() {
        slint_build::compile("ui/app.slint").expect("slint build failed");
    }
}
