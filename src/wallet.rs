use k256::ecdsa::SigningKey;
use sha3::{Digest, Keccak256};

use crate::{Error, ASSET, CHAIN_ID, TOKEN_NAME, TOKEN_VERSION};

const DOMAIN_TYPE: &str =
    "EIP712Domain(string name,string version,uint256 chainId,address verifyingContract)";
const AUTHORIZATION_TYPE: &str = "TransferWithAuthorization(address from,address to,uint256 value,uint256 validAfter,uint256 validBefore,bytes32 nonce)";

/// EOA signer. Never prints or exports the private key.
pub struct Wallet {
    key: SigningKey,
    address: [u8; 20],
}

impl Wallet {
    pub fn from_bytes(secret: &[u8; 32]) -> Result<Self, Error> {
        let key = SigningKey::from_slice(secret).map_err(|_| Error::Key)?;
        let pubkey = key.verifying_key().to_encoded_point(false);
        let hash = Keccak256::digest(&pubkey.as_bytes()[1..]);
        let mut address = [0; 20];
        address.copy_from_slice(&hash[12..]);
        Ok(Self { key, address })
    }

    pub fn address(&self) -> String {
        hex_prefixed(self.address)
    }

    pub(crate) fn address_bytes(&self) -> [u8; 20] {
        self.address
    }

    pub(crate) fn sign(
        &self,
        to: [u8; 20],
        amount: u128,
        after: u64,
        before: u64,
        nonce: [u8; 32],
    ) -> Result<String, Error> {
        let mut domain = Keccak256::new();
        domain.update(Keccak256::digest(DOMAIN_TYPE));
        domain.update(Keccak256::digest(TOKEN_NAME));
        domain.update(Keccak256::digest(TOKEN_VERSION));
        domain.update(uint_word(CHAIN_ID.into()));
        domain.update(address_word(decode_address(ASSET)?));

        let mut auth = Keccak256::new();
        auth.update(Keccak256::digest(AUTHORIZATION_TYPE));
        auth.update(address_word(self.address));
        auth.update(address_word(to));
        auth.update(uint_word(amount));
        auth.update(uint_word(after.into()));
        auth.update(uint_word(before.into()));
        auth.update(nonce);

        let mut prehash = Keccak256::new();
        prehash.update([0x19, 0x01]);
        prehash.update(domain.finalize());
        prehash.update(auth.finalize());
        let (signature, recovery) = self
            .key
            .sign_prehash_recoverable(&prehash.finalize())
            .map_err(|_| Error::Signing)?;
        if recovery.is_x_reduced() {
            return Err(Error::Signing);
        }
        let mut wire = [0; 65];
        wire[..64].copy_from_slice(&signature.to_bytes());
        wire[64] = 27 + u8::from(recovery.is_y_odd());
        Ok(hex_prefixed(wire))
    }
}

pub(crate) fn decode_address(address: &str) -> Result<[u8; 20], Error> {
    let mut bytes = [0; 20];
    hex::decode_to_slice(
        address.strip_prefix("0x").ok_or(Error::Address)?,
        &mut bytes,
    )
    .map_err(|_| Error::Address)?;
    if bytes == [0; 20] {
        return Err(Error::Address);
    }
    Ok(bytes)
}

fn address_word(address: [u8; 20]) -> [u8; 32] {
    let mut word = [0; 32];
    word[12..].copy_from_slice(&address);
    word
}

fn uint_word(value: u128) -> [u8; 32] {
    let mut word = [0; 32];
    word[16..].copy_from_slice(&value.to_be_bytes());
    word
}

pub(crate) fn hex_prefixed(bytes: impl AsRef<[u8]>) -> String {
    format!("0x{}", hex::encode(bytes))
}
