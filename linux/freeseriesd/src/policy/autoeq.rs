//! owned by WP23: AutoEq: the cached INDEX.md, queried by streaming, dropped after idle.

/// This area runs in the daemon (`hello.owns`, plan §15). The UI keeps running it while false.
pub const OWNED: bool = false;
