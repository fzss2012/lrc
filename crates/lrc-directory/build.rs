fn main() {
    let path = "../../scripts/deploy/personal-remote.env";
    println!("cargo:rerun-if-changed={path}");
    let config = std::fs::read_to_string(path).expect("read personal remote deployment config");
    for key in ["DIRECTORY_ENDPOINT", "SIGNAL_ENDPOINT"] {
        let prefix = format!("{key}=");
        let value = config
            .lines()
            .find_map(|line| line.strip_prefix(&prefix))
            .expect("missing personal remote deployment endpoint");
        println!("cargo:rustc-env=LRC_{key}={}", value.trim());
    }
}
