//! Hostile entity implementations.
//!
//! Those mobs are aggressive creatures that attack players on sight.

/// Hostile blaze entity module.
pub mod blaze;
/// Hostile endermite entity module.
pub mod endermite;
pub use blaze::BlazeEntity;
pub use endermite::EndermiteEntity;
pub mod creeper; // Eternal
pub use creeper::CreeperEntity; // Eternal
pub mod spider; // Eternal
pub use spider::SpiderEntity; // Eternal
pub mod enderman; // Eternal
pub use enderman::EndermanEntity; // Eternal
pub mod zombie; // Eternal
pub use zombie::ZombieEntity; // Eternal
pub mod skeleton; // Eternal
pub use skeleton::SkeletonEntity; // Eternal
pub mod ghast;
mod sun_burn; // Eternal // Eternal
pub use ghast::GhastEntity; // Eternal
pub mod magma_cube; // Eternal
pub use magma_cube::MagmaCubeEntity; // Eternal
pub mod piglin; // Eternal
pub use piglin::PiglinEntity; // Eternal
pub mod zombified_piglin; // Eternal
pub use zombified_piglin::ZombifiedPiglinEntity; // Eternal
