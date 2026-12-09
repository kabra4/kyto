"""
Kyto embedded Python worker runtime.
Communicates with the Rust coordinator over a Unix domain socket using newline-delimited JSON.
Zero external dependencies (stdlib only); interoperates seamlessly with installed pytest 7/8/9
and provides a built-in fallback pytest shim when pytest is not installed.

Rust embeds every file of this package (see `src/worker/script.rs`), writes them to a
content-hashed temp dir and runs `kyto_worker_entry.py`, which calls `kyto_worker.main.main()`.
"""
