//! F03. Test-only peer, deliberately outside both Grelot namespaces.
use glib::variant::ToVariant;
use std::cell::Cell;
use std::io::Write;
const PATH: &str = "/test/Probe";
const IFACE: &str = "test.Probe";

fn main() {
    let fault = std::env::args().nth(1).unwrap_or_default();
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).unwrap();
    let xml = r#"<node><interface name="test.Probe">
        <method name="Missing"/><method name="Emit"/>
        <method name="Purge"/><method name="Count"><arg direction="out" type="u"/></method>
        <signal name="Event"><arg type="u"/></signal>
    </interface></node>"#;
    let info = gio::DBusNodeInfo::for_xml(xml)
        .unwrap()
        .lookup_interface(IFACE)
        .unwrap();
    let rows = Cell::new(1_u32);
    let _registration = bus
        .register_object(PATH, &info)
        .method_call(move |c, sender, _, _, name, _, call| {
            let destination = sender.expect("unique sender");
            match name {
                "Missing" if fault == "body" => call.return_dbus_error("test.Probe.Missing", ""),
                "Missing" => {
                    let msg = gio::DBusMessage::new();
                    msg.set_message_type(gio::DBusMessageType::Error);
                    msg.set_error_name("test.Probe.Missing");
                    msg.set_reply_serial(call.message().serial());
                    msg.set_destination(Some(destination));
                    c.send_message(&msg, gio::DBusSendMessageFlags::NONE)
                        .unwrap();
                }
                "Emit" => {
                    let to = if fault.starts_with(':') {
                        &fault
                    } else {
                        destination
                    };
                    c.emit_signal(
                        Some(to),
                        PATH,
                        IFACE,
                        "Event",
                        Some(&(73_u32,).to_variant()),
                    )
                    .unwrap();
                    call.return_value(None);
                }
                "Purge" => {
                    if fault != "stale" {
                        rows.set(0);
                    }
                    call.return_value(None);
                }
                "Count" => call.return_value(Some(&(rows.get(),).to_variant())),
                _ => unreachable!(),
            }
        })
        .build()
        .unwrap();
    println!("{}", bus.unique_name().unwrap());
    std::io::stdout().flush().unwrap();
    glib::MainLoop::new(None, false).run();
}
