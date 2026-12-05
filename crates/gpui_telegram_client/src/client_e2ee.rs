use crate::client::TelegramClient;
use crate::e2ee::{E2eeError, compute_safety_number_emojis};
use gpui_telegram_proto::e2ee::{EncryptedEnvelope, PublishPreKeysResponse};

impl TelegramClient {
    pub fn e2ee_init_and_publish_prekeys<'a>(
        &'a self,
        otpk_batch_size: usize,
    ) -> impl std::future::Future<Output = Result<PublishPreKeysResponse, E2eeError>> + Send + 'a
    {
        self.e2ee.init_and_publish_prekeys(otpk_batch_size)
    }

    pub fn e2ee_encrypt_dm<'a>(
        &'a self,
        recipient_user_id: u64,
        plaintext: &'a [u8],
    ) -> impl std::future::Future<Output = Result<EncryptedEnvelope, E2eeError>> + Send + 'a {
        self.e2ee.encrypt_dm(recipient_user_id, plaintext)
    }

    pub fn e2ee_encrypt_group<'a>(
        &'a self,
        chat_id: i64,
        member_user_ids: &'a [u64],
        plaintext: &'a [u8],
    ) -> impl std::future::Future<
        Output = Result<(Option<EncryptedEnvelope>, EncryptedEnvelope), E2eeError>,
    > + Send
    + 'a {
        self.e2ee.encrypt_group(chat_id, member_user_ids, plaintext)
    }
}
