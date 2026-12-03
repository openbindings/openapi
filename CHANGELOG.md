# Changelog

## Working draft

- Hosts can use `Options.direct_loopback = DirectLoopback::Every` to allow bearer
  authentication over HTTP wherever they guarantee a direct loopback route on every hop.
  Use `DirectLoopback::Origins` for the per-origin guarantee formerly set through
  `Options.direct_loopback_origins`. The default requires HTTPS for bearer authentication.
