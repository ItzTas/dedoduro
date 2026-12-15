use clap::Parser;

#[derive(Parser)]
#[command(version)]
struct Cli;

fn main() {
    Cli::parse();
    println!("dedo {}", env!("CARGO_PKG_VERSION"));
}
