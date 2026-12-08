//! Platform info spike: printerList / paperSizeInfo / machineId / addresses.
//! Writes a line-per-fact report to %TEMP%\wininfo-result.txt.

use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows::Win32::Graphics::Gdi::DEVMODEW;
use windows::Win32::Graphics::Printing::{
    EnumPrintersW, PRINTER_ENUM_CONNECTIONS, PRINTER_ENUM_LOCAL, PRINTER_INFO_2W,
};

// wingdi DeviceCapabilitiesW is not generated in windows 0.58; declare it.
#[link(name = "gdi32")]
extern "system" {
    fn DeviceCapabilitiesW(
        pdevice: *const u16,
        pport: *const u16,
        fwcapability: u16,
        output: *mut core::ffi::c_void,
        devmode: *const DEVMODEW,
    ) -> i32;
}
use windows::Win32::NetworkManagement::IpHelper::{
    GetAdaptersAddresses, GET_ADAPTERS_ADDRESSES_FLAGS, GAA_FLAG_SKIP_ANYCAST,
    GAA_FLAG_SKIP_MULTICAST, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::IfOperStatusUp;
use windows::Win32::Networking::WinSock::{AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn pwstr_to_string(p: windows::core::PWSTR) -> String {
    if p.0.is_null() {
        String::new()
    } else {
        p.to_string().unwrap_or_default()
    }
}

unsafe fn pcwstr_to_string(p: PCWSTR) -> String {
    if p.0.is_null() {
        String::new()
    } else {
        p.to_string().unwrap_or_default()
    }
}

fn report(line: String) {
    println!("{line}");
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let path = std::path::PathBuf::from(std::env::var("TEMP").unwrap_or_default())
        .join("wininfo-result.txt");
    {
        use std::fs::OpenOptions;
        if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{line}");
        }
    }
}

fn main() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(
            None,
            windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
        );

        // ------------------------------------------------ machineId
        let guid_key = wide(r"SOFTWARE\Microsoft\Cryptography");
        let guid_value = wide("MachineGuid");
        let mut guid_buf = [0u16; 128];
        let mut guid_len = (guid_buf.len() * 2) as u32;
        let reg = RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(guid_key.as_ptr()),
            PCWSTR(guid_value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(guid_buf.as_mut_ptr().cast()),
            Some(&mut guid_len),
        );
        if reg.0 == 0 {
            let len = (guid_len as usize / 2).saturating_sub(1);
            let guid = String::from_utf16_lossy(&guid_buf[..len]);
            report(format!("MACHINEID|{guid}"));
        } else {
            report(format!("MACHINEID|error {reg:?}"));
        }

        // ------------------------------------------------ addresses
        if let Ok(sock) = std::net::UdpSocket::bind("0.0.0.0:0") {
            if sock.connect("8.8.8.8:53").is_ok() {
                if let Ok(addr) = sock.local_addr() {
                    report(format!("IP|{addr}"));
                }
            }
        }

        let mut adapters_len = 16 * 1024u32;
        let mut adapters = vec![0u8; adapters_len as usize];
        let flags = GET_ADAPTERS_ADDRESSES_FLAGS(0x0004 | 0x0008);
        let mut rc = GetAdaptersAddresses(
            AF_UNSPEC.0 as u32,
            flags,
            None,
            Some(adapters.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut adapters_len,
        );
        if rc == ERROR_INSUFFICIENT_BUFFER.0 {
            adapters = vec![0u8; adapters_len as usize];
            rc = GetAdaptersAddresses(
                AF_UNSPEC.0 as u32,
                flags,
                None,
                Some(adapters.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
                &mut adapters_len,
            );
        }
        if rc != 0 {
            report(format!("SPIKE-FAIL GetAdaptersAddresses rc={rc}"));
            std::process::exit(2);
        }
        let mut current = adapters.as_ptr()
            as *const IP_ADAPTER_ADDRESSES_LH;
        while !current.is_null() {
            let adapter = unsafe { &*current };
            if adapter.OperStatus == IfOperStatusUp && adapter.IfType != 24 {
                // 24 = IF_TYPE_SOFTWARE_LOOPBACK
                let mac: Vec<String> = adapter
                    .PhysicalAddress
                    .iter()
                    .take(adapter.PhysicalAddressLength as usize)
                    .map(|b| format!("{b:02X}"))
                    .collect();
                if !mac.is_empty() {
                    report(format!("MAC|{}", mac.join(":")));
                }
                let mut unicast = adapter.FirstUnicastAddress;
                while !unicast.is_null() {
                    let ua = unsafe { &*unicast };
                    let sa = ua.Address.lpSockaddr;
                    let family = unsafe { (*sa).sa_family };
                    if family == AF_INET {
                        let v = unsafe { (*(sa as *const SOCKADDR_IN)).sin_addr.S_un.S_addr };
                        let b = v.to_be_bytes();
                        report(format!(
                            "ADAPTER4|{}.{}.{}.{}",
                            b[0], b[1], b[2], b[3]
                        ));
                    } else if family == AF_INET6 {
                        let b = unsafe { (*(sa as *const SOCKADDR_IN6)).sin6_addr.u.Byte };
                        let segs: Vec<String> = (0..8)
                            .map(|i| {
                                format!("{:x}", u16::from_be_bytes([b[i * 2], b[i * 2 + 1]]))
                            })
                            .collect();
                        report(format!("ADAPTER6|{}", segs.join(":")));
                    }
                    unicast = ua.Next;
                }
                break;
            }
            current = adapter.Next;
        }


        // ------------------------------------------------ printers (level 2)
        let flags = PRINTER_ENUM_LOCAL | PRINTER_ENUM_CONNECTIONS;
        let mut needed = 0u32;
        let mut count = 0u32;
        let _ = EnumPrintersW(flags, PCWSTR::null(), 2, None, &mut needed, &mut count);
        let mut buf = vec![0u8; needed.max(1) as usize];
        if EnumPrintersW(
            flags,
            PCWSTR::null(),
            2,
            Some(&mut buf),
            &mut needed,
            &mut count,
        )
        .is_err()
        {
            report("SPIKE-FAIL EnumPrintersW".into());
            std::process::exit(2);
        }
        let infos =
            std::slice::from_raw_parts(buf.as_ptr() as *const PRINTER_INFO_2W, count as usize);
        report(format!("PRINTERS count={count}"));

        for info in infos {
            let name = pwstr_to_string(info.pPrinterName);
            let driver = pwstr_to_string(info.pDriverName);
            let port = pcwstr_to_string(PCWSTR(info.pPortName.as_ptr()));
            let is_default = (info.Attributes & 0x4) != 0;
            report(format!(
                "PRINTER|name={name}|driver={driver}|port={port}|isDefault={is_default}|status={}|attr={:#x}",
                info.Status, info.Attributes
            ));

            report(format!("PAPERS-START|{name}|{port}"));
            // paper sizes: DC_PAPERS(16) ids, DC_PAPERSIZE(18) [w,h] 0.1mm,
            // DC_PAPERNAMES(17) WCHAR[64] each — the exact triple the wire uses.
            const DC_PAPERS: i32 = 16;
            const DC_PAPERSIZE: i32 = 18;
            const DC_PAPERNAMES: i32 = 17;
            let name_w = wide(&name);
            let port_w = wide(&port);
            let n = DeviceCapabilitiesW(
                name_w.as_ptr(),
                port_w.as_ptr(),
                DC_PAPERS as u16,
                std::ptr::null_mut(),
                std::ptr::null(),
            );
            if n <= 0 {
                report(format!("PAPERS|{name}|none"));
                continue;
            }
            report(format!("PAPERS-COUNT|{n}"));
            let n = n as usize;
            let mut papers = vec![0u16; n * 2];
            let mut sizes = vec![0i32; n * 4];
            let mut names = vec![0u16; n * 64];
            DeviceCapabilitiesW(
                name_w.as_ptr(),
                port_w.as_ptr(),
                DC_PAPERS as u16,
                papers.as_mut_ptr().cast(),
                std::ptr::null(),
            );
            report(format!("P1 papers={:?}", &papers[..(n as usize).min(3)]));
            DeviceCapabilitiesW(
                name_w.as_ptr(),
                port_w.as_ptr(),
                DC_PAPERSIZE as u16,
                sizes.as_mut_ptr().cast(),
                std::ptr::null(),
            );
            report(format!("P2 sizes={:?}", &sizes[..((n as usize).min(3)) * 2]));
            DeviceCapabilitiesW(
                name_w.as_ptr(),
                port_w.as_ptr(),
                DC_PAPERNAMES as u16,
                names.as_mut_ptr().cast(),
                std::ptr::null(),
            );
            report(format!(
                "P3 names={}",
                String::from_utf16_lossy(&names[..8])
            ));
            for i in 0..(n as usize) {
                let base = i * 64;
                let len = names[base..base + 64]
                    .iter()
                    .take_while(|c| **c != 0)
                    .count();
                let paper_name = String::from_utf16_lossy(&names[base..base + len]);
                report(format!(
                    "PAPER|{}|{}x{}|raw={}",
                    paper_name, sizes[i * 2], sizes[i * 2 + 1], papers[i]
                ));
            }
        }

        report("WININFO-DONE".into());
    }
}
