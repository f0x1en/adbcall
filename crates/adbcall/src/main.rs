use std::io::IsTerminal;
use std::process::ExitCode;

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let (stdout, stderr, stdin) = (std::io::stdout(), std::io::stderr(), std::io::stdin());
    let interactive = stdin.is_terminal() && stdout.is_terminal();
    let color = stdout.is_terminal() && std::env::var_os("NO_COLOR").is_none();
    let mut term = adbcall::cli::Term {
        out: &mut stdout.lock(),
        err: &mut stderr.lock(),
        input: &mut stdin.lock(),
        interactive,
        color,
    };
    let code = adbcall::cli::run(std::env::args_os(), &mut term).await;
    ExitCode::from(u8::try_from(code).unwrap_or(1))
}
