//! Integration with the `apis-saltans` Zigbee hardware abstraction.
//!
//! Wrap an initialized [`Ncp`] in [`NcpDriver`] to use the `apis-saltans` hardware
//! API. The driver uses the NCP's existing EZSP connection and callback handler.
//!
//! # Driver implementation
//!
//! [`NcpDriver`] implements [`apis_saltans_hw::Driver`]. The implementation maps
//! identity lookup, scans, permit-joining, route discovery, address lookup, and
//! APSDE data requests to typed EZSP commands and high-level NCP workflows.
//! It advertises 2.4 GHz Network Update support and uses firmware processing
//! for address discovery and Basic Network Updates.
//!
//! [`crate::Builder::start`] returns an [`Ncp`] inside its build result. Wrap it
//! to create the hardware actor and spawn the returned future alongside the
//! EZSP transport, callback bridge, and event handler tasks.
//!
//! ```
//! use std::num::NonZeroUsize;
//!
//! use apis_saltans_hw::Driver;
//! use ezsp::apis_saltans::NcpDriver;
//!
//! # fn into_hardware_actor(ncp: ezsp::Ncp) {
//! let (hardware, actor) = NcpDriver::new(ncp).into_actor(NonZeroUsize::MIN);
//! # drop((hardware, actor));
//! # }
//! ```
//!
//! # Optional backup operations
//!
//! [`NcpDriver`] implements `NetworkDump` and `NetworkRestore`. Explicit
//! hardware actor registration enables dispatch; default registration stays
//! disabled. An explicitly configured offline token profile enables capture and
//! verified offline storage restoration. EZSP v8 can use the same traits for a
//! rejoin backup. Its restore requires explicit opt-in and can form a running network.
//! Initialize an idle restore target with [`crate::Builder::prepare`]. To use
//! the builder's configured radio transmit power for v8 restore, read it with
//! [`crate::Builder::radio_tx_power`] before preparing the target and pass it to
//! [`NcpDriver::with_restore_tx_power`].
//!
//! See [`backup`] for the offline firmware contract. Actor registration advertises
//! dispatch support. The backend checks firmware and snapshot compatibility at runtime.
//!
//! # Endpoints
//!
//! `apis_saltans_hw::zdp::SimpleDescriptor` converts into [`crate::Endpoint`]
//! for [`crate::Builder::start`]. The reverse conversion is used by
//! `Driver::get_endpoints`. A reverse conversion can fail when an `Endpoint`
//! contains an unsupported profile ID; the driver logs and omits such a
//! descriptor.
//!
//! # Events and incoming messages
//!
//! EZSP child additions, trust-center, stack-status, and final `messageSent` callbacks
//! convert into the corresponding `apis_saltans_hw::Event::Device`,
//! `apis_saltans_hw::Event::Network`, and `apis_saltans_hw::Event::Apsde`
//! categories. Trust-center join and rejoin events require an allow decision,
//! with `NoAction` also accepted for secured rejoins. Departure events use the
//! callback's `DeviceLeft` status independently of the policy decision.
//!
//! Incoming APS messages convert into
//! `apis_saltans_hw::aps::apsde::DataIndication` values, preserving APSDE
//! delivery type, profile, cluster, payload, and link quality. EZSP reports
//! broadcast delivery without its original network destination, so the
//! indication uses the all-devices broadcast selector. EZSP provides neither
//! a reception timestamp nor a device-key-pair handle, so both
//! backend-defined context values are `()`.
//!
//! # Errors
//!
//! Crate [`crate::Error`] values convert to
//! `apis_saltans_hw::Error::Backend`, preserving the concrete error as its
//! source. Final acknowledged-unicast `messageSent` statuses are preserved in
//! `apis_saltans_hw::aps::apsde::DataConfirm` values.

use self::backup::OfflineTokenProfile;
use crate::Ncp;
use crate::ncp::DEFAULT_RADIO_TX_POWER;

pub mod backup;
mod conversion;
mod error;
mod ncp;

/// An initialized EZSP NCP adapted to the `apis-saltans` hardware API.
///
/// The driver owns its [`Ncp`] and delegates to the existing connection and
/// callback workflows. Applications can move the driver into the hardware actor
/// with [`apis_saltans_hw::Driver::into_actor`].
#[derive(Debug)]
pub struct NcpDriver {
    ncp: Ncp,
    backup_profile: Option<OfflineTokenProfile>,
    restore_tx_power: i8,
}

impl NcpDriver {
    /// Wraps an initialized EZSP NCP with a default v8 restore power of 8 dBm.
    #[must_use]
    pub const fn new(ncp: Ncp) -> Self {
        Self {
            ncp,
            backup_profile: None,
            restore_tx_power: DEFAULT_RADIO_TX_POWER,
        }
    }

    /// Borrows the wrapped EZSP NCP for direct access to its connection.
    #[must_use]
    pub const fn ncp(&self) -> &Ncp {
        &self.ncp
    }

    /// Returns the wrapped EZSP NCP, consuming the driver.
    #[must_use]
    pub fn into_ncp(self) -> Ncp {
        self.ncp
    }

    /// Sets the radio transmit power in dBm used when an EZSP v8 restore forms the network.
    #[must_use]
    pub const fn with_restore_tx_power(mut self, restore_tx_power: i8) -> Self {
        self.restore_tx_power = restore_tx_power;
        self
    }
}
