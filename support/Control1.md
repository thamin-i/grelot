# Grelot Control1

The release service and interface are `io.github.thamin_i.Grelot.Control1`.
The object path is `/io/github/thamin_i/Grelot/Control1`. The owner component
represents the publishing account `thamin-i`. The standard notification
interface continues to report protocol version 1.3.

Discover both the control name and `org.freedesktop.Notifications` through
`org.freedesktop.DBus.GetNameOwner`. They must resolve to the same unique
connection. Address controls to that unique owner with auto-start disabled.
Observe ownership changes before subsequent operations. A lost reply can
leave an operation's outcome unknown.

| Method | Input | Output |
| --- | --- | --- |
| Focus, Dismiss, InvokeDefault, ShowActions, ToggleExpand | `a{sv}` | empty |
| Next, Previous | `a{sv}` | empty |
| DismissAll | `a{sv}` | `u` |
| OpenPending | empty | empty |
| PurgePending | `b` | `t` |
| Lock | empty | `s` |
| LockWithId, CheckHold | `s` | `s` |
| Unlock | `s` | empty |
| GetStatus | empty | `ta{sv}` |
| Reload | empty | `asa{s(vv)}` |

`StatusChanged` carries a `t` revision. Read a fresh snapshot with
`GetStatus`. Target dictionaries accept the options allowed by the
operation, with `id` typed as `u` and `output` as `s`. A bulk operation
accepts output scope. Purging saved Pending requires `true`. Keep hold
identifiers private.
