fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match doinu::cli::run(&args) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("doinu: {e:#}");
            std::process::exit(1);
        }
    }
}
