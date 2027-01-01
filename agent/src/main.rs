mod agent;
mod auth;
mod cache;
mod completion;
mod context;
mod documents;
mod edits;
mod exclusion;
mod http;
mod models;
mod nes_prompt;
mod nes_response;
mod protocol;
mod rename;
mod similar;
#[cfg(test)]
mod testutil;
mod token;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

/// Threads for what blocks: stdio, name lookups, git and the similarity search.
/// They only exist while there is something to do.
const MAX_BLOCKING_THREADS: usize = 16;

fn main() -> std::io::Result<()> {
    // The agent mostly waits for the editor and the network, and moves what
    // takes long to the blocking threads: one thread is enough for the rest.
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(MAX_BLOCKING_THREADS)
        .build()?
        .block_on(serve());
    Ok(())
}

async fn serve() {
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(line) = rx.recv().await {
            let _ = stdout.write_all(line.as_bytes()).await;
            let _ = stdout.write_all(b"\n").await;
            let _ = stdout.flush().await;
        }
    });

    let state = agent::AppState::new(tx, token::TokenStore::default());
    let stdin = BufReader::new(tokio::io::stdin());
    let mut lines = stdin.lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if !line.trim().is_empty() {
            agent::handle_line(&state, &line).await;
        }
    }
    // EOF: cancel everything, then let the writer flush once the last sender is gone.
    state.cancel_all().await;
    drop(state);
    let _ = writer.await;
}
