# rhema-runtime-kit

The host-side runtime services shared by Rhema frontends. The shell
macros live in `rhema-bash`; this crate owns the monitoring and state
that make those macros useful in a session.

## Jobs

`jobs::JobsHandle` watches one conversation's background jobs. Local
sessions hold the backend's event stream. SSH and other remote
sessions poll the backend through the sandbox because the event stream
is not reachable from the host.

The handle exposes the running rows for a frontend's status display and
a finish feed for delivery. `steering()` returns the same `Steering`
source the host agent drains at turn boundaries. A frontend with an
idle prompt loop can use `take_finished()` for its display and
`take_notifications()` for the next prompt. The delivery methods retire
their own half of a finish, so a notice does not consume the model's
notification.

## Vision and session state

`shared::wire_local` provisions separate job and image directories for
one local session. `shared::wire` provisions them below a sandbox's
shared session root. The returned `Wirings` must stay alive for as long
as the shells use their environment; dropping a wiring removes its
state directory.

`vision::SandboxVisionPull` reads staged images through the sandbox
file route and removes them after the read. `kits` contains the static
sandbox kit descriptions and the remote environment assembly shared by
the TUI and headless runner.

The `test-support` feature exposes fixed job handles for frontend
tests. Production frontends do not enable it.

## Tests

```sh
cargo test -p rhema-runtime-kit
```

The tests use scripted backends and sandboxes. They do not need a live
provider or a remote machine.
