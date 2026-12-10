# WiMac modules (beta)

Modules are small separate programs that add items to WiMac's bar. They run as their own processes, so a crashing or hanging module can't take WiMac down. The design is in ADR-016.

## Enabling a module

Modules are off until you list them in `%LOCALAPPDATA%\WiMac\config.toml`. WiMac ships one sample, a Pomodoro timer:

```toml
[[module]]
id = "pomodoro"
path = 'C:\Users\<you>\AppData\Local\Programs\WiMac\wimac-pomodoro.exe'
enabled = true
capabilities = ["bar.item", "notice", "island"]
```

`capabilities` is what **you** allow. A module only gets the capabilities it asks for *and* you list:

| Capability | Lets the module |
|---|---|
| `bar.item` | Show up to 3 short text items in the bar (24 characters each) and receive clicks on them |
| `notice` | Show short notices |
| `island` | Show a live activity in the notch (up to 32 characters) while nothing is playing |

Changes apply when WiMac Settings saves the config or when WiMac restarts. In safe mode no modules run.

## How WiMac runs a module

1. WiMac creates a named pipe, `\.\pipe\<instance>.module.<id>`. Only your user account and SYSTEM can open it, remote clients are refused, and only one instance can exist.
2. It starts the module's `.exe` with `--wimac-pipe <name>`, with no console window.
3. It accepts the connection only from that exact process (its process ID is checked).
4. The module sends `hello`, and WiMac replies `welcome` with the granted capabilities.
5. Every message is size-checked (frames up to 64 KiB) and validated. Each module can send at most 100 messages per second.
6. When a module crashes, WiMac restarts it after 1 s, then 5 s, then 30 s. If it keeps crashing, WiMac turns it off and shows a notice. A module that ran for a minute starts the count again.
7. When WiMac quits, it sends `shutdown` and waits 3 s, then ends the process.

## Writing a module in Rust

Use the `wimac-module` crate (`crates/wimac-module`):

```rust
let m = wimac_module::Module::connect("My module", "1.0", &["bar.item"])?;
m.set_item("status", "Ready", Some("My module's status"))?;
while let Some(event) = m.next_event() {
    match event {
        wimac_module::Event::Click(key) => m.set_item(&key, "Clicked", None)?,
        wimac_module::Event::Shutdown => break,
    }
}
```

Build it as a Windows GUI program (`#![windows_subsystem = "windows"]`) so no console appears. `modules/wimac-pomodoro` is a complete example.

## The protocol (any language)

Each frame is a 4-byte little-endian length followed by UTF-8 JSON. Every message has `"type"` and may have `"id"`. Unknown fields are ignored. An unknown `type` gets an `error` reply.

From the module:
- `{"type":"hello","contract":1,"name":"…","version":"…","capabilities":["bar.item"]}`
- `{"type":"item.set","key":"timer","text":"25:00","tooltip":"…"}`. Keys are 1–32 characters of `a-z 0-9 - _`.
- `{"type":"item.remove","key":"timer"}`
- `{"type":"notice","text":"…"}`
- `{"type":"activity.set","text":"Focus 18:42"}` and `{"type":"activity.clear"}` (needs `island`)

From WiMac:
- `{"type":"welcome","contract":1,"granted":["bar.item"]}`
- `{"type":"click","key":"timer"}`
- `{"type":"shutdown"}`
- `{"type":"error","message":"…"}`
