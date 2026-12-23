//! What the SSH service and the screen exchange in the data folder of the package.
pub mod files;
pub mod request;
pub mod status;

/// If this is the package `sshd.user`, which works without root, and not `sshd.root`.
pub fn without_root(package: &str) -> bool {
    package.ends_with(".sshd.user")
}

/// The app ID of the service in a package.
pub fn service(package: &str) -> String {
    format!("{package}.service")
}

/// The arguments of `ssh` for a login.
pub fn login(user: &str, address: &str, port: u16) -> String {
    if port == 22 { format!("{user}@{address}") } else { format!("-p {port} {user}@{address}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_another_port_is_in_the_login() {
        assert_eq!(login("root", "192.0.2.1", 22), "root@192.0.2.1");
        assert_eq!(login("owner", "192.0.2.1", 2222), "-p 2222 owner@192.0.2.1");
    }

    #[test]
    fn the_package_id_selects_the_variant() {
        assert!(without_root("org.example.sshd.user"));
        assert!(!without_root("org.example.sshd.root") && !without_root("org.example.sshd.tools.user"));
    }
}
