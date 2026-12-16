# Host Services

The shared layer never reaches the network or a host-only feature on its own.
Everything of that kind goes through the `host_services::HostServices` trait,
which the host implements.

```rust,ignore
struct MyHostServices;

impl tokensave_mcp::host_services::HostServices for MyHostServices {
    fn update_check_enabled(&self) -> bool { true }
    fn fetch_latest_version(&self) -> Option<String> { /* ... */ None }
}

// Once, at startup, before building a server or running a hook.
tokensave_mcp::host_services::install(Box::new(MyHostServices));
```

`install` takes effect only on its first call and returns whether that call
registered the services. `get()` returns them, or `NoHostServices` when none
were installed.

## Methods

Every method has a default that turns its behavior off, so a host implements
only what it supports.

| Method | Default | Used for |
|---|---|---|
| `telemetry_enabled` | `false` | Whether anonymous savings telemetry may be uploaded. |
| `upload_is_due(config, now)` | `false` | Whether pending savings are due for upload. |
| `flush_pending(amount)` | `None` | Uploads pending savings. |
| `update_check_enabled` | `false` | Whether the server may check for a newer host release. |
| `fetch_latest_version` | `None` | Latest released host version. Blocking. |
| `update_notice(latest)` | `None` | Agent-facing notice when the host is outdated. |
| `caveman_cooperation_enabled(project)` | `false` | Adds the Caveman paragraph to the `initialize` instructions. |
| `record_tool_call(...)` | no-op | Feeds a live activity view (the CLI's `tokensave monitor`). |
| `http_json(request)` | `None` | Bounded JSON HTTP request, used for OSV lookups. |
| `estimate_usd_saved(tokens)` | `None` | US dollar estimate that `tokensave_gain` adds to its report. |

`http_json` requests carry a method, URL, optional JSON body, timeout and
`max_response_bytes`. The host must not follow redirects, must stop reading
past the size limit and must give up after the timeout. `None` means the host
offers no network access; callers report that as an unavailable lookup, not a
failure.

## Rules for this crate

- Put every new network-backed or host-specific behavior behind a
  `HostServices` method with an offline default.
- Implement the host side in the host (for the CLI, in tokensave-cli), never
  here.
- A change to the trait crosses the repository boundary: land it here with
  tests, publish, then update the CLI. See
  [Development and Releases](DEVELOPMENT.md#changes-across-repositories).
