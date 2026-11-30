use std::collections::HashMap;
use std::time::Duration;

use zbus::blocking::{Connection, Proxy, connection::Builder};
use zbus::proxy::MethodFlags;
use zbus::zvariant::OwnedValue;

pub(crate) type Properties = HashMap<String, OwnedValue>;

pub(crate) fn system_bus() -> Option<Connection> {
    Builder::system()
        .ok()?
        .method_timeout(Duration::from_millis(200))
        .build()
        .ok()
}

pub(crate) fn properties(
    bus: &Connection,
    service: &str,
    path: &str,
    interface: &str,
) -> Option<Properties> {
    Proxy::new(bus, service, path, "org.freedesktop.DBus.Properties")
        .ok()?
        .call_with_flags("GetAll", MethodFlags::NoAutoStart.into(), &(interface,))
        .ok()?
}

pub(crate) fn value<'a, T>(properties: &'a Properties, name: &str) -> Option<T>
where
    T: TryFrom<&'a OwnedValue>,
{
    T::try_from(properties.get(name)?).ok()
}
