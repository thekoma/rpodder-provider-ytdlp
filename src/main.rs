//! The YouTube provider as an external rpodder plugin: newline-delimited
//! JSON-RPC 2.0 on stdin and stdout, logs on stderr.

fn main() {
    rpodder_provider_sdk::run(rpodder_provider_ytdlp::YtDlp::new())
}
