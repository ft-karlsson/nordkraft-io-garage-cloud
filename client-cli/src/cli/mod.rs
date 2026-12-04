//! Terminal presentation: coloured output and prompts over the `core` layer.
//! `--json` serialises what core returned; nothing here talks to the API.

pub(crate) mod containers;
pub(crate) mod deploy;
pub(crate) mod expose;
pub(crate) mod ingress;
pub(crate) mod specs;
pub(crate) mod usage;
