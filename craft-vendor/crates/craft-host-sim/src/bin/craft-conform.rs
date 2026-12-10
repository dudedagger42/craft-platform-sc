fn main() -> std::process::ExitCode {
    craft_host_sim::cli::conform_main(std::env::args().skip(1).collect())
}
