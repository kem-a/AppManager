fn main() {
    glib_build_tools::compile_resources(
        &["data/resources"],
        "data/resources/app-manager.gresource.xml",
        "app-manager.gresource",
    );
}
