mod cli;
mod daemon;
mod wayland;

fn main() {
    if let Err(err) = cli::run() {
        eprintln!("aimborder: {err}");
        std::process::exit(1);
    }
}
