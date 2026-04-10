mod cli;
mod pipeline;

fn main() -> anyhow::Result<()> {
    cli::run()
}
