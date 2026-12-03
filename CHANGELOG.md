# Changelog

## Working draft

- Hosts can use `Options.direct_loopback = DirectLoopback::Every` to allow bearer
  authentication over HTTP wherever they guarantee a direct loopback route on every hop.
  Use `DirectLoopback::Origins` for the per-origin guarantee formerly set through
  `Options.direct_loopback_origins`. The default requires HTTPS for bearer authentication.
- Pin openapi-client to `325f055`, which resolves `localhost` only to loopback addresses
  for direct connections in the native reqwest client.
