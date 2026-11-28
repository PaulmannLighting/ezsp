//! Conversion of complete incoming EZSP messages to APSDE indications.
//!
//! The indication preserves the sender, endpoints, multicast group, profile,
//! cluster, payload, and link quality exposed by EZSP. EZSP does not attach a
//! reception timestamp or APS key-pair handle, so both backend-defined context
//! values are `()`.
//! Broadcasts use the all-devices selector because EZSP reports the delivery
//! type without the original NWK broadcast address.

use apis_saltans_hw::aps::apsde::{
    DataIndication, IndicationMetadata, IndicationStatus, IndividualEndpoint, NetworkAddress,
    ReceivedDestination, Security, Source,
};
use apis_saltans_hw::core::short_id::Broadcast;
use apis_saltans_hw::core::{Endpoint, GroupId};
use bytes::Bytes;

use crate::DefragmentedMessage;
use crate::apis_saltans::conversion::ParseApsFrameError;
use crate::ember::message::Incoming;

const COORDINATOR_NETWORK_ADDRESS: u16 = 0x0000;

impl TryFrom<DefragmentedMessage> for DataIndication<Bytes, ()> {
    type Error = ParseApsFrameError;

    fn try_from(message: DefragmentedMessage) -> Result<Self, Self::Error> {
        let aps_frame = message.aps_frame();
        let typ = message.typ().map_err(ParseApsFrameError::MessageType)?;
        let destination_id = aps_frame.destination_endpoint();
        let destination_endpoint = Endpoint::try_from(destination_id)
            .map_err(|_| ParseApsFrameError::DestinationEndpoint(destination_id))?;
        let destination = match typ {
            Incoming::Broadcast | Incoming::BroadcastLoopback => ReceivedDestination::Broadcast {
                address: Broadcast::AllDevices,
                endpoint: destination_endpoint,
            },
            Incoming::Unicast | Incoming::UnicastReply => ReceivedDestination::Network {
                address: NetworkAddress::new(COORDINATOR_NETWORK_ADDRESS)
                    .expect("the coordinator address is a valid APSDE network address"),
                endpoint: IndividualEndpoint::new(destination_endpoint)
                    .ok_or(ParseApsFrameError::DestinationEndpoint(destination_id))?,
            },
            Incoming::Multicast | Incoming::MulticastLoopback => ReceivedDestination::Group(
                GroupId::new(aps_frame.group_id())
                    .ok_or_else(|| ParseApsFrameError::GroupId(aps_frame.group_id()))?,
            ),
            Incoming::ManyToOneRouteRequest => {
                return Err(ParseApsFrameError::MessageType(typ.into()));
            }
        };
        let source_endpoint = Endpoint::try_from(aps_frame.source_endpoint())
            .ok()
            .and_then(IndividualEndpoint::new)
            .ok_or_else(|| ParseApsFrameError::SourceEndpoint(aps_frame.source_endpoint()))?;
        let source_address = NetworkAddress::new(message.sender())
            .ok_or_else(|| ParseApsFrameError::SourceAddress(message.sender()))?;
        let metadata = IndicationMetadata {
            destination,
            source: Source::Network {
                address: source_address,
                endpoint: source_endpoint,
            },
            profile_id: aps_frame.profile_id(),
            cluster_id: aps_frame.cluster_id(),
            status: IndicationStatus::success(),
            security: Security::NetworkKey,
            link_quality: message.last_hop_lqi(),
            rx_time: (),
        };

        Ok(Self::new(
            metadata,
            message.into_message().into_iter().collect(),
        ))
    }
}
