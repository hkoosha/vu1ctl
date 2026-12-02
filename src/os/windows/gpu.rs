//! GPU temperatures and fan speeds as the WDDM 2.4+ driver reports them to
//! Task Manager: D3DKMT adapter performance data, any vendor, any user.
//! Software adapters and adapters without a PCI address are left out.
use std::collections::BTreeSet;
use std::ptr;

use windows_sys::Wdk::Graphics::Direct3D::{
    D3DKMT_ADAPTER_PERFDATA,
    D3DKMT_ADAPTER_PERFDATACAPS,
    D3DKMT_ADAPTERADDRESS,
    D3DKMT_ADAPTERINFO,
    D3DKMT_ADAPTERREGISTRYINFO,
    D3DKMT_ADAPTERTYPE,
    D3DKMT_CLOSEADAPTER,
    D3DKMT_ENUMADAPTERS2,
    D3DKMT_QUERYADAPTERINFO,
    D3DKMTCloseAdapter,
    D3DKMTEnumAdapters2,
    D3DKMTQueryAdapterInfo,
    KMTQAITYPE_ADAPTERADDRESS,
    KMTQAITYPE_ADAPTERPERFDATA,
    KMTQAITYPE_ADAPTERPERFDATA_CAPS,
    KMTQAITYPE_ADAPTERREGISTRYINFO,
    KMTQAITYPE_ADAPTERTYPE,
    KMTQUERYADAPTERINFOTYPE,
};

use crate::sensors::windows::{
    self,
    Channel,
    PciAddress,
};

/// `D3DKMT_ADAPTERTYPE`'s SoftwareDevice bit.
const SOFTWARE_DEVICE: u32 = 1 << 2;

/// An open adapter handle, closed on drop.
#[derive(Debug)]
struct Handle(u32);
impl Drop for Handle {
    fn drop(&mut self) {
        let close = D3DKMT_CLOSEADAPTER { hAdapter: self.0 };
        // SAFETY: a handle D3DKMTEnumAdapters2 opened, closed once.
        unsafe { D3DKMTCloseAdapter(&close) };
    }
}
impl Handle {
    /// Fills `data` with what the adapter says about `kind`; false when it
    /// says nothing.
    fn query<T>(
        &self,
        kind: KMTQUERYADAPTERINFOTYPE,
        data: &mut T,
    ) -> bool {
        let mut query = D3DKMT_QUERYADAPTERINFO {
            hAdapter: self.0,
            Type: kind,
            pPrivateDriverData: ptr::from_mut(data).cast(),
            PrivateDriverDataSize: size_of::<T>() as u32,
        };
        // SAFETY: `data` is the structure `kind` fills, alive for the call.
        unsafe { D3DKMTQueryAdapterInfo(&mut query) >= 0 }
    }
    /// The first physical adapter's performance data.
    fn performance(&self) -> Option<D3DKMT_ADAPTER_PERFDATA> {
        let mut data = D3DKMT_ADAPTER_PERFDATA::default();
        self.query(KMTQAITYPE_ADAPTERPERFDATA, &mut data)
            .then_some(data)
    }
}

/// A GPU that reports a temperature or a fan speed.
#[derive(Debug)]
struct Adapter {
    handle: Handle,
    address: PciAddress,
    name: String,
    temperature: bool,
    fan: bool,
}
impl Adapter {
    /// What `handle` is, when it is a GPU worth reading.
    fn of(handle: Handle) -> Option<Self> {
        let mut kind = D3DKMT_ADAPTERTYPE::default();
        // SAFETY: every bit pattern is a valid u32.
        if !handle.query(KMTQAITYPE_ADAPTERTYPE, &mut kind)
            || unsafe { kind.Anonymous.Value } & SOFTWARE_DEVICE != 0
        {
            return None;
        }
        let mut address = D3DKMT_ADAPTERADDRESS::default();
        if !handle.query(KMTQAITYPE_ADAPTERADDRESS, &mut address) {
            return None;
        }
        let mut registry = D3DKMT_ADAPTERREGISTRYINFO::default();
        let name =
            if handle.query(KMTQAITYPE_ADAPTERREGISTRYINFO, &mut registry) {
                let units = &registry.AdapterString;
                let end = units.iter().position(|&unit| unit == 0);
                String::from_utf16_lossy(&units[..end.unwrap_or(units.len())])
            }
            else {
                String::new()
            };
        let mut caps = D3DKMT_ADAPTER_PERFDATACAPS::default();
        if !handle.query(KMTQAITYPE_ADAPTERPERFDATA_CAPS, &mut caps) {
            caps = D3DKMT_ADAPTER_PERFDATACAPS::default();
        }
        let performance = handle.performance()?;
        let temperature =
            caps.TemperatureMax != 0 || performance.Temperature != 0;
        let fan = caps.MaxFanRPM != 0 || performance.FanRPM != 0;
        (temperature || fan).then(|| Self {
            handle,
            address: PciAddress {
                bus: address.BusNumber,
                device: address.DeviceNumber,
                function: address.FunctionNumber,
            },
            name,
            temperature,
            fan,
        })
    }
}

/// Every hardware adapter, opened.
fn adapters() -> Vec<Handle> {
    let mut enumeration = D3DKMT_ENUMADAPTERS2 {
        NumAdapters: 0,
        pAdapters: ptr::null_mut(),
    };
    // SAFETY: a count query.
    if unsafe { D3DKMTEnumAdapters2(&mut enumeration) } < 0 {
        return Vec::new();
    }
    let mut infos =
        vec![D3DKMT_ADAPTERINFO::default(); enumeration.NumAdapters as usize];
    enumeration.pAdapters = infos.as_mut_ptr();
    // SAFETY: room for `NumAdapters` entries; a count grown since is
    // refused, not overrun.
    if unsafe { D3DKMTEnumAdapters2(&mut enumeration) } < 0 {
        return Vec::new();
    }
    infos.truncate(enumeration.NumAdapters as usize);
    infos.iter().map(|info| Handle(info.hAdapter)).collect()
}

/// The GPUs, found on first use and again on every `list`.
#[derive(Debug, Default)]
pub(super) struct Gpus {
    adapters: Option<Vec<Adapter>>,
}
impl Gpus {
    /// The channels of the GPUs `wanted` accepts; `refresh` looks for GPUs
    /// again.
    pub(super) fn channels(
        &mut self,
        wanted: &dyn Fn(&str) -> bool,
        refresh: bool,
    ) -> Vec<Channel> {
        if refresh || self.adapters.is_none() {
            let mut seen = BTreeSet::new();
            self.adapters = Some(
                adapters()
                    .into_iter()
                    .filter_map(Adapter::of)
                    // Several handles of one GPU would give one chip twice.
                    .filter(|adapter| seen.insert(adapter.address))
                    .collect(),
            );
        }
        let mut channels = Vec::new();
        for adapter in self.adapters.iter().flatten() {
            if !wanted(&windows::gpu_chip(adapter.address)) {
                continue;
            }
            let performance = adapter.handle.performance();
            if adapter.temperature {
                channels.push(Channel::gpu_temperature(
                    adapter.address,
                    &adapter.name,
                    performance.map(|data| data.Temperature),
                ));
            }
            if adapter.fan {
                channels.push(Channel::gpu_fan(
                    adapter.address,
                    &adapter.name,
                    performance.map(|data| data.FanRPM),
                ));
            }
        }
        channels
    }
}
