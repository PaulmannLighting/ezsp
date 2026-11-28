//! `apis_saltans_hw::Driver` implementation for [`NcpDriver`].
//!
//! The wrapped [`Ncp`] owns the endpoint descriptors registered by
//! [`crate::Builder`]. `Driver::get_endpoints` converts them to `apis-saltans`
//! simple descriptors. Unsupported profile IDs are logged and omitted.
//!
//! Driver operations map to EZSP as follows:
//!
//! - PAN and IEEE identity use `getNetworkParameters` and `getEui64`,
//!   respectively;
//! - active and energy scans translate the typed channel mask and duration into
//!   EZSP values and use [`Ncp`] callback aggregation;
//! - ZDP Network Update capabilities declare 2.4 GHz support and use firmware
//!   processing for Basic Network Updates;
//! - permit-joining duration is truncated to whole seconds and clamped to
//!   `u8::MAX` seconds;
//! - route requests use a high-RAM many-to-one concentrator request;
//! - address translation uses typed device short IDs with the EZSP
//!   address-table lookup commands; and
//! - APSDE request transmission delegates to explicit-source
//!   [`Ncp::unicast`](crate::Ncp::unicast), [`Ncp::broadcast`](crate::Ncp::broadcast),
//!   or [`Ncp::multicast`](crate::Ncp::multicast).
//!
//! The APS profile, cluster, source endpoint, correlation counter, radius, and
//! transmission options come from the supplied APSDE request. EZSP assigns its
//! own APS sequence internally. Acknowledged transmission, APS security, and
//! fragmentation-permitted flags control EZSP APS retry, encryption, and host
//! fragmentation, respectively; the mapped options are combined with the
//! baseline options stored by [`Ncp`].
//! Network and broadcast destinations preserve their requested endpoint, while
//! groups use the profile's broadcast endpoint and zero nonmember radius.
//!
//! A successful transmit call means that EZSP accepted the request. Its later
//! `messageSent` callback is translated into an APSDE data confirmation.
//!
//! [`Ncp`]: crate::Ncp

use std::time::Duration;

use apis_saltans_hw::aps::apsde::{Alias, DataRequest, NetworkAddress, RequestDestination};
use apis_saltans_hw::core::short_id::Device;
use apis_saltans_hw::core::{IeeeAddress, Profile};
use apis_saltans_hw::zdp::SimpleDescriptor;
use apis_saltans_hw::{
    ChannelMask, Driver, Error, FoundNetwork, NetworkUpdateBands, ScanDuration, ScannedChannel,
    TxOptions,
};
use bytes::Bytes;
use log::error;

use super::NcpDriver;
use crate::ember::concentrator;
use crate::{Messaging, MulticastOptions, Networking, Utilities};

const DEFAULT_RADIUS_COUNTER: u8 = 0;
const DEFAULT_MULTICAST_NONMEMBER_RADIUS: u8 = 0;
const GROUP_BROADCAST_ADDRESS: u16 = 0xFFFF;
const SUPPORTED_TX_OPTIONS: TxOptions = TxOptions::ACKNOWLEDGED_TRANSMISSION
    .union(TxOptions::SECURITY_ENABLED)
    .union(TxOptions::FRAGMENTATION_PERMITTED);

/// Invalid value encountered while crossing the hardware driver boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
enum BoundaryError {
    /// The NCP reported a channel outside the Zigbee page-zero range.
    #[error("NCP returned invalid Zigbee channel: {0}")]
    InvalidChannel(u8),

    /// The NCP reported a short ID that is not allocated to a device.
    #[error("NCP returned invalid device short ID: {0:#06X}")]
    InvalidShortId(u16),

    /// Address lookup produced a reserved or broadcast NWK address.
    #[error("NCP returned invalid network address: {0:#06X}")]
    InvalidNetworkAddress(u16),

    /// A group transmission used a profile unknown to `apis-saltans`.
    #[error("Cannot transmit APS group frame with unknown profile: {0:#06X}")]
    UnknownProfile(u16),

    /// EZSP cannot select bindings from an APSDE bound request.
    #[error("EZSP cannot transmit an APSDE request using binding resolution")]
    BoundDestination,

    /// EZSP cannot preserve an APSDE NWK source alias in this send path.
    #[error("EZSP cannot transmit this APSDE request with a NWK source alias")]
    SourceAlias,

    /// EZSP multicast supports only the all-devices NWK broadcast selector.
    #[error("Unsupported APSDE group broadcast address: {0:#06X}")]
    GroupBroadcastAddress(u16),

    /// EZSP cannot set a hop radius on an APS unicast request.
    #[error("Unsupported APSDE unicast radius: {0}")]
    UnicastRadius(u8),

    /// The request uses APSDE transmission options unavailable through EZSP.
    #[error("Unsupported APSDE transmission options: {0}")]
    TxOptions(TxOptions),
}

impl Driver for NcpDriver {
    fn network_update_bands(&self) -> Option<NetworkUpdateBands> {
        Some(NetworkUpdateBands::Ghz2_4)
    }

    #[allow(
        clippy::unused_async_trait_impl,
        reason = "trait implementations use async fn syntax consistently"
    )]
    async fn get_endpoints(&self) -> Result<Box<[SimpleDescriptor]>, Error> {
        Ok(self
            .ncp
            .endpoints()
            .iter()
            .cloned()
            .filter_map(|endpoint| {
                endpoint
                    .try_into()
                    .inspect_err(|error| error!("Failed to translate endpoint: {error:?}"))
                    .ok()
            })
            .collect())
    }

    async fn get_pan_id(&mut self) -> Result<u16, Error> {
        let (_, parameters) = self.ncp.connection().get_network_parameters().await?;
        Ok(parameters.pan_id())
    }

    async fn get_ieee_address(&mut self) -> Result<IeeeAddress, Error> {
        Ok(self.ncp.connection().get_eui64().await?.into())
    }

    async fn scan_networks(
        &mut self,
        channel_mask: ChannelMask,
        duration: ScanDuration,
    ) -> Result<Vec<FoundNetwork>, Error> {
        self.ncp
            .scan_networks(channel_mask.bits(), duration.into())
            .await
            .map_err(Error::backend)?
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<_, _>>()
            .map_err(|channel| Error::backend(BoundaryError::InvalidChannel(channel)))
    }

    async fn scan_channels(
        &mut self,
        channel_mask: ChannelMask,
        duration: ScanDuration,
    ) -> Result<Vec<ScannedChannel>, Error> {
        self.ncp
            .scan_channels(channel_mask.bits(), duration.into())
            .await
            .map_err(Error::backend)?
            .into_iter()
            .map(TryInto::try_into)
            .collect::<Result<_, _>>()
            .map_err(|channel| Error::backend(BoundaryError::InvalidChannel(channel)))
    }

    async fn allow_joins(&mut self, duration: Duration) -> Result<Duration, Error> {
        let seconds = u8::try_from(duration.as_secs()).unwrap_or(u8::MAX);
        self.ncp.connection().permit_joining(seconds.into()).await?;
        Ok(Duration::from_secs(u64::from(seconds)))
    }

    async fn route_request(&mut self, radius: u8) -> Result<(), Error> {
        Ok(self
            .ncp
            .connection()
            .send_many_to_one_route_request(concentrator::Type::HighRam, radius)
            .await?)
    }

    async fn short_id_to_ieee_address(&mut self, short_id: Device) -> Result<IeeeAddress, Error> {
        Ok(self
            .ncp
            .connection()
            .lookup_eui64_by_node_id(short_id.into())
            .await?
            .into())
    }

    async fn ieee_address_to_short_id(
        &mut self,
        ieee_address: IeeeAddress,
    ) -> Result<Device, Error> {
        let short_id = self
            .ncp
            .connection()
            .lookup_node_id_by_eui64(ieee_address.into())
            .await?;

        Device::new(short_id).ok_or_else(|| Error::backend(BoundaryError::InvalidShortId(short_id)))
    }

    async fn transmit(&mut self, request: DataRequest<Bytes>, counter: u8) -> Result<(), Error> {
        let fragmentation_permitted = validate_tx_options(request.tx_options())?;
        reject_alias(request.alias())?;

        match request.destination() {
            RequestDestination::Bound => Err(Error::backend(BoundaryError::BoundDestination)),
            RequestDestination::Network { address, endpoint } => {
                reject_unicast_radius(request.radius_counter())?;
                self.transmit_unicast(
                    request,
                    counter,
                    address,
                    endpoint.into(),
                    fragmentation_permitted,
                )
                .await
            }
            RequestDestination::Extended { address, endpoint } => {
                reject_unicast_radius(request.radius_counter())?;
                let address = self.resolve_transmission_address(address).await?;
                self.transmit_unicast(
                    request,
                    counter,
                    address,
                    endpoint.into(),
                    fragmentation_permitted,
                )
                .await
            }
            RequestDestination::Broadcast { address, endpoint } => {
                self.transmit_broadcast(request, counter, address.as_u16(), endpoint.into())
                    .await
            }
            RequestDestination::Group {
                address,
                broadcast_address,
            } => {
                self.transmit_group(
                    request,
                    counter,
                    address.as_u16(),
                    broadcast_address.as_u16(),
                )
                .await
            }
        }
    }
}

impl NcpDriver {
    /// Resolves an extended destination, retaining lookup failures as backend errors.
    async fn resolve_transmission_address(
        &self,
        address: IeeeAddress,
    ) -> Result<NetworkAddress, Error> {
        let short_id = self
            .ncp
            .connection()
            .lookup_node_id_by_eui64(address.into())
            .await
            .map_err(Error::backend)?;
        NetworkAddress::new(short_id)
            .ok_or_else(|| Error::backend(BoundaryError::InvalidNetworkAddress(short_id)))
    }

    /// Sends a validated unicast request to a direct or resolved network address.
    async fn transmit_unicast(
        &mut self,
        request: DataRequest<Bytes>,
        counter: u8,
        address: NetworkAddress,
        endpoint: u8,
        fragmentation_permitted: bool,
    ) -> Result<(), Error> {
        let aps_options = request.tx_options().into();
        Ok(self
            .ncp
            .unicast(
                request.source_endpoint().get().into(),
                address.as_u16(),
                request.profile_id(),
                request.cluster_id(),
                endpoint,
                request.into_asdu(),
                aps_options,
                counter,
                fragmentation_permitted,
            )
            .await?)
    }

    /// Sends a broadcast request with its requested endpoint and radius.
    async fn transmit_broadcast(
        &mut self,
        request: DataRequest<Bytes>,
        counter: u8,
        address: u16,
        endpoint: u8,
    ) -> Result<(), Error> {
        let aps_options = request.tx_options().into();
        let radius = request.radius_counter();
        Ok(self
            .ncp
            .broadcast(
                request.source_endpoint().get().into(),
                address,
                request.profile_id(),
                request.cluster_id(),
                endpoint,
                request.into_asdu(),
                radius,
                aps_options,
                counter,
            )
            .await?)
    }

    /// Validates and sends a group request using the profile's broadcast endpoint.
    async fn transmit_group(
        &mut self,
        request: DataRequest<Bytes>,
        counter: u8,
        address: u16,
        broadcast_address: u16,
    ) -> Result<(), Error> {
        if broadcast_address != GROUP_BROADCAST_ADDRESS {
            return Err(Error::backend(BoundaryError::GroupBroadcastAddress(
                broadcast_address,
            )));
        }
        let profile_id = request.profile_id();
        let profile = Profile::try_from(profile_id)
            .map_err(|_| Error::backend(BoundaryError::UnknownProfile(profile_id)))?;

        let aps_options = request.tx_options().into();
        let radius = request.radius_counter();
        Ok(self
            .ncp
            .multicast(
                request.source_endpoint().get().into(),
                address,
                profile_id,
                request.cluster_id(),
                profile.broadcast_endpoint().into(),
                request.into_asdu(),
                MulticastOptions::new(radius, DEFAULT_MULTICAST_NONMEMBER_RADIUS),
                aps_options,
                counter,
            )
            .await?)
    }
}

fn validate_tx_options(tx_options: TxOptions) -> Result<bool, Error> {
    let unsupported = tx_options.difference(SUPPORTED_TX_OPTIONS);
    if unsupported.is_empty() {
        Ok(tx_options.contains(TxOptions::FRAGMENTATION_PERMITTED))
    } else {
        Err(Error::backend(BoundaryError::TxOptions(unsupported)))
    }
}

fn reject_alias(alias: Alias) -> Result<(), Error> {
    if matches!(alias, Alias::None) {
        Ok(())
    } else {
        Err(Error::backend(BoundaryError::SourceAlias))
    }
}

fn reject_unicast_radius(radius: u8) -> Result<(), Error> {
    if radius == DEFAULT_RADIUS_COUNTER {
        Ok(())
    } else {
        Err(Error::backend(BoundaryError::UnicastRadius(radius)))
    }
}

#[cfg(test)]
mod tests {
    use apis_saltans_hw::TxOptions;

    use super::{DEFAULT_RADIUS_COUNTER, reject_unicast_radius, validate_tx_options};

    const NON_DEFAULT_RADIUS: u8 = DEFAULT_RADIUS_COUNTER + 1;

    #[test]
    fn validates_supported_transmission_options() {
        assert!(
            !validate_tx_options(TxOptions::ACKNOWLEDGED_TRANSMISSION)
                .expect("acknowledgement is supported")
        );
        assert!(
            validate_tx_options(TxOptions::FRAGMENTATION_PERMITTED)
                .expect("fragmentation is supported")
        );
    }

    #[test]
    fn rejects_unsupported_transmission_options() {
        assert!(validate_tx_options(TxOptions::USE_NWK_KEY).is_err());
        assert!(validate_tx_options(TxOptions::INCLUDE_EXTENDED_NONCE).is_err());
    }

    #[test]
    fn accepts_only_the_default_unicast_radius() {
        assert!(reject_unicast_radius(DEFAULT_RADIUS_COUNTER).is_ok());
        assert!(reject_unicast_radius(NON_DEFAULT_RADIUS).is_err());
    }
}
