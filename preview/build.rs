fn main() {
    let config = slint_build::CompilerConfiguration::new().with_library_paths(tizenforge_ui::library_paths());
    slint_build::compile_with_config("../crates/tizenforge-ssh-ui/ui/app.slint", config).unwrap();
}
