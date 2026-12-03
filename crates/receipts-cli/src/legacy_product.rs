//! Compatibility replies for retired product entitlement commands.

use std::ffi::OsStr;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Operation {
    ProductLogin,
    ProductLogout,
    ProductEntitlementStatus,
    UpgradeInfo,
}

impl Operation {
    pub fn from_token(token: &OsStr) -> Option<Self> {
        match token.to_str()? {
            "PRODUCT_LOGIN" => Some(Self::ProductLogin),
            "PRODUCT_LOGOUT" => Some(Self::ProductLogout),
            "PRODUCT_ENTITLEMENT_STATUS" => Some(Self::ProductEntitlementStatus),
            "UPGRADE_INFO" => Some(Self::UpgradeInfo),
            _ => None,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct RetirementReply {
    protocol_version: u8,
    operation: Operation,
    status: &'static str,
    reason: &'static str,
    provider_setup: &'static str,
}

pub fn retirement_reply(operation: Operation) -> RetirementReply {
    RetirementReply {
        protocol_version: 1,
        operation,
        status: "RETIRED",
        reason: "PUBLIC_SOURCE_CAPABILITIES",
        provider_setup: "Configure provider credentials locally; provider authorization and policy still apply.",
    }
}
