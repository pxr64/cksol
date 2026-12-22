use crate::{
    runtime::CanisterRuntime,
    sol_transfer::{CreateTransferError, sign_transaction},
    state::{SplSweep, event::Signer},
};
use solana_address::Address;
use solana_hash::Hash;
use solana_instruction::{AccountMeta, Instruction};
use solana_transaction::Transaction;

#[cfg(test)]
mod tests;
pub mod withdrawal;

pub use withdrawal::build_spl_withdrawal_message;

/// Creates the classic associated token account of `owner` for `mint` unless it exists.
pub fn create_associated_token_account_instruction(
    payer: &Address,
    owner: &Address,
    mint: &Address,
    destination_ata: &Address,
) -> Instruction {
    // The SPL helper derives the ATA again. Use the address captured at acceptance.
    Instruction {
        program_id: spl_associated_token_account_interface::program::id(),
        accounts: vec![
            AccountMeta::new(*payer, true),
            AccountMeta::new(*destination_ata, false),
            AccountMeta::new_readonly(*owner, false),
            AccountMeta::new_readonly(*mint, false),
            AccountMeta::new_readonly(solana_sdk_ids::system_program::ID, false),
            AccountMeta::new_readonly(spl_token_interface::id(), false),
        ],
        data: vec![1], // CreateIdempotent
    }
}

/// Builds one classic SPL Token `TransferChecked`, signed by the source owner.
/// Account creation, closing and transaction signing are separate operations.
pub fn transfer_checked_instruction(
    source: &Address,
    mint: &Address,
    destination: &Address,
    authority: &Address,
    amount: u64,
    decimals: u8,
) -> Instruction {
    spl_token_interface::instruction::transfer_checked(
        &spl_token_interface::id(),
        &source.to_bytes().into(),
        &mint.to_bytes().into(),
        &destination.to_bytes().into(),
        &authority.to_bytes().into(),
        &[],
        amount,
        decimals,
    )
    .expect("BUG: transfer_checked only rejects a foreign token program id")
}

/// Signs an SPL sweep with the minter and the deposit owner.
/// Returns the signed transaction and its signers in signature order.
pub async fn sign_spl_sweep_transaction<R: CanisterRuntime>(
    runtime: &R,
    sweep: &SplSweep,
    recent_blockhash: Hash,
) -> Result<(Transaction, Vec<Signer>), CreateTransferError> {
    let mut transaction = Transaction::new_unsigned(sweep.sweep_message(recent_blockhash));
    let signers = sweep.signers().to_vec();
    sign_transaction(
        &mut transaction,
        signers.iter().map(Signer::derivation_path),
        &runtime.signer(),
    )
    .await?;
    Ok((transaction, signers))
}
