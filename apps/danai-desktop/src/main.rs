#![forbid(unsafe_code)]
use dioxus::prelude::*;

/// Native desktop host entry point.
///
/// The packaged Leptos/WASM asset adapter will be attached to this host in the
/// desktop integration milestone; this bootstrap intentionally does not
/// duplicate the Leptos UI in Dioxus components.
fn main() {
    dioxus::LaunchBuilder::desktop().launch(App);
}

#[component]
fn App() -> Element {
    rsx! {
        div {
            style: "font-family: sans-serif; padding: 32px; background: #111311; color: #edf0eb; min-height: 100vh;",
            h1 { "DANAI Desktop Host" }
            p { "Native Dioxus host initialized." }
            p { "Leptos UI asset integration is the next host milestone." }
        }
    }
}
