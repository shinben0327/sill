//! Bonjour on Windows: the home door advertised as `_sill._tcp` through Windows' own DNS-SD
//! (`DnsServiceRegister`, Windows 10 and later; `NWListener.Service` on the Mac, Avahi on Linux),
//! with core's TXT record ([`sill_core::advertise::txt_record`]). Windows answers for this
//! machine's `.local` name itself.

#![allow(unsafe_code)] // Windows' API is C: each unsafe block says why it holds

use std::ffi::c_void;
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{bail, Result};
use windows::core::PCWSTR;
use windows::Win32::NetworkManagement::Dns::{
    DnsServiceConstructInstance, DnsServiceDeRegister, DnsServiceFreeInstance, DnsServiceRegister,
    DNS_SERVICE_INSTANCE, DNS_SERVICE_REGISTER_REQUEST,
};

/// What `DnsServiceRegister` answers when it has started (`DNS_REQUEST_PENDING`).
const DNS_REQUEST_PENDING: u32 = 9506;

/// A NUL-terminated UTF-16 copy of `s`.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Called by Windows when a registration or its withdrawal is done.
unsafe extern "system" fn done(status: u32, context: *const c_void, instance: *const DNS_SERVICE_INSTANCE) {
    // SAFETY: `context` is the `Sender` this module leaked for the request; it outlives every
    // callback, as the request does (freed in `Drop`, after the withdrawal's callback or timeout).
    let tx = unsafe { &*context.cast::<mpsc::Sender<u32>>() };
    let _ = tx.send(status);
    if !instance.is_null() {
        // SAFETY: Windows hands over the instance it made for the callback.
        unsafe { DnsServiceFreeInstance(instance.cast_mut()) };
    }
}

/// A registered service; [`Advertisement::withdraw`] unregisters it.
#[derive(Debug)]
pub struct Advertisement {
    request: Box<DNS_SERVICE_REGISTER_REQUEST>,
    status: mpsc::Receiver<u32>,
    sender: *mut mpsc::Sender<u32>,
    /// The name it has.
    pub name: String,
}

// SAFETY: the raw pointers are owned by the advertisement and only used through `&mut self`.
unsafe impl Send for Advertisement {}

impl Advertisement {
    /// Registers `name` on `port` with `txt` (each `key=value`).
    pub async fn register(name: &str, port: u16, txt: Vec<Vec<u8>>) -> Result<Advertisement> {
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || Advertisement::register_blocking(&name, port, &txt)).await?
    }

    fn register_blocking(name: &str, port: u16, txt: &[Vec<u8>]) -> Result<Advertisement> {
        let instance_name = wide(&format!("{name}.{}.local", sill_protocol::SERVICE_TYPE));
        let host = sill_core::os::host_name().unwrap_or_else(|| "windows".into());
        let host_name = wide(&format!("{host}.local"));
        let pairs: Vec<(Vec<u16>, Vec<u16>)> = txt
            .iter()
            .map(|entry| {
                let pair = String::from_utf8_lossy(entry);
                let (k, v) = pair.split_once('=').unwrap_or((&pair, ""));
                (wide(k), wide(v))
            })
            .collect();
        let keys: Vec<PCWSTR> = pairs.iter().map(|(k, _)| PCWSTR(k.as_ptr())).collect();
        let values: Vec<PCWSTR> = pairs.iter().map(|(_, v)| PCWSTR(v.as_ptr())).collect();
        // SAFETY: every string is NUL-terminated and alive for the call; Windows copies them.
        let instance = unsafe {
            DnsServiceConstructInstance(
                PCWSTR(instance_name.as_ptr()),
                PCWSTR(host_name.as_ptr()),
                None,
                None,
                port,
                0,
                0,
                u32::try_from(keys.len())?,
                keys.as_ptr(),
                values.as_ptr(),
            )
        };
        if instance.is_null() {
            bail!("Windows would not make the DNS-SD instance");
        }
        let (tx, status) = mpsc::channel();
        let sender = Box::into_raw(Box::new(tx));
        let request = Box::new(DNS_SERVICE_REGISTER_REQUEST {
            Version: 1, // DNS_QUERY_REQUEST_VERSION1
            InterfaceIndex: 0,
            pServiceInstance: instance,
            pRegisterCompletionCallback: Some(done),
            pQueryContext: sender.cast(),
            ..Default::default()
        });
        let advertisement = Advertisement { request, status, sender, name: name.to_owned() };
        // SAFETY: the request and its instance live in `advertisement` until it is dropped.
        let started = unsafe { DnsServiceRegister(&raw const *advertisement.request, None) };
        if started != DNS_REQUEST_PENDING {
            bail!("DnsServiceRegister refused ({started})");
        }
        match advertisement.status.recv_timeout(Duration::from_secs(10)) {
            Ok(0) => {
                tracing::info!("advertising \"{name}\" ({}) on port {port}", sill_protocol::SERVICE_TYPE);
                Ok(advertisement)
            }
            Ok(status) => bail!("DNS-SD registration failed ({status})"),
            Err(_) => bail!("DNS-SD registration did not finish within 10 s"),
        }
    }

    /// Unregisters.
    pub async fn withdraw(self) {
        let _ = tokio::task::spawn_blocking(move || {
            // SAFETY: the request is the one registered, still alive.
            let started = unsafe { DnsServiceDeRegister(&raw const *self.request, None) };
            if started == DNS_REQUEST_PENDING {
                let _ = self.status.recv_timeout(Duration::from_secs(5));
            }
            drop(self);
        })
        .await;
    }
}

impl Drop for Advertisement {
    fn drop(&mut self) {
        // SAFETY: the instance and the sender were made in `register_blocking`; no callback runs
        // after the withdrawal's (or after the process stops caring, at exit).
        unsafe {
            DnsServiceFreeInstance(self.request.pServiceInstance);
            drop(Box::from_raw(self.sender));
        }
    }
}
