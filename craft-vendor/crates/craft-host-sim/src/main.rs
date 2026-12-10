fn main() -> std::process::ExitCode {
    craft_host_sim::cli::host_sim(std::env::args().skip(1).collect())
}
