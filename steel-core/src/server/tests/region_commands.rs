//! Eternal: `/clone`, `/fillbiome` and `/forceload` through the real dispatcher, the way a
//! chat or console command reaches them, including `from`/`to` another world.

use std::{
    slice,
    sync::{Arc, Mutex},
};

use steel_registry::{
    blocks::block_state_ext::BlockStateExt as _, init_vanilla_registry, vanilla_biomes,
    vanilla_blocks,
};
use steel_utils::{BlockPos, ChunkPos, types::UpdateFlags};
use tokio::runtime::Builder;

use super::test_server_with_worlds;
use crate::{
    behavior::init_behaviors,
    block_entity::init_block_entities,
    command::{
        execution::{
            CommandExecutionContext, CommandResultCallback, CommandSource,
            ExecutionCommandSource as _, ExecutionStop,
        },
        sender::CommandSender,
    },
    config::ResolvedDomainConfig,
    permission::PermissionSubjectIndex,
    server::Server,
    test_support::{fresh_test_derived_world, fresh_test_world, insert_ready_full_chunk},
    world::World,
};

/// Runs one command; returns `(success, result)` or `None` when it does not parse.
fn run(server: &Arc<Server>, command: &str) -> Option<(bool, i32)> {
    let source = CommandSource::new(CommandSender::Console, Arc::clone(server));
    let chain = {
        let dispatcher = server.command_dispatcher.read();
        let parse = dispatcher.parse(command, source.clone());
        dispatcher.context_chain(parse)
    };
    let chain = match chain {
        Ok(chain) => chain,
        Err(error) => {
            eprintln!("{command}: {error}");
            return None;
        }
    };
    let outcome = Arc::new(Mutex::new(None));
    let sink = Arc::clone(&outcome);
    let callback = CommandResultCallback::new(move |success, result| {
        if let Ok(mut slot) = sink.lock() {
            *slot = Some((success, result));
        }
    });
    let mut execution = CommandExecutionContext::for_source(&source);
    execution.queue_initial_command(
        chain,
        source.with_callback(callback),
        CommandResultCallback::empty(),
    );
    assert!(matches!(execution.run(), ExecutionStop::Completed));
    let result = *outcome.lock().ok()?;
    result
}

fn block_at(world: &World, pos: BlockPos) -> &'static str {
    world.get_block_state(pos).get_block().key.path.as_ref()
}

struct Fixture {
    server: Arc<Server>,
    first: Arc<World>,
    second: Arc<World>,
}

fn with_worlds(key: &'static str, test: impl FnOnce(Fixture)) {
    init_vanilla_registry();
    init_behaviors();
    init_block_entities();
    let first_fixture = fresh_test_world(key);
    let first = Arc::clone(&first_fixture.world);
    let second_fixture = fresh_test_derived_world(&first, "other");
    let second = Arc::clone(&second_fixture.world);
    for world in [&first, &second] {
        for x in -1..=2 {
            for z in -1..=2 {
                insert_ready_full_chunk(world, ChunkPos::new(x, z));
            }
        }
    }
    let Ok(runtime) = Builder::new_current_thread().enable_all().build() else {
        panic!("test runtime should initialize");
    };
    runtime.block_on(async {
        let domain = ResolvedDomainConfig {
            name: first.domain().to_owned(),
            default_world: first.key.clone(),
            worlds: vec![first.key.clone(), second.key.clone()],
        };
        let loaded = [Arc::clone(&first), Arc::clone(&second)];
        let Ok(server) = test_server_with_worlds(
            domain.name.clone(),
            slice::from_ref(&domain),
            &loaded,
            PermissionSubjectIndex::new(),
        )
        .await
        else {
            panic!("test server should initialize");
        };
        test(Fixture {
            server,
            first,
            second,
        });
    });
}

#[test]
fn clone_command_copies_within_and_between_worlds() {
    with_worlds("region_clone", |fixture| {
        let Fixture {
            server,
            first,
            second,
        } = fixture;
        assert_eq!(run(&server, "setblock 1 64 1 stone"), Some((true, 1)));
        assert_eq!(run(&server, "setblock 2 64 1 dirt"), Some((true, 1)));

        // Plain clone, replace/normal spelled out, strict.
        assert_eq!(run(&server, "clone 1 64 1 2 64 1 10 64 1"), Some((true, 2)));
        assert_eq!(block_at(&first, BlockPos::new(10, 64, 1)), "stone");
        assert_eq!(block_at(&first, BlockPos::new(11, 64, 1)), "dirt");
        assert_eq!(
            run(&server, "clone 1 64 1 2 64 1 10 66 1 replace normal"),
            Some((true, 2))
        );
        assert_eq!(
            run(&server, "clone 1 64 1 2 64 1 strict 10 68 1"),
            None,
            "strict follows the destination, not precedes it"
        );
        assert_eq!(
            run(&server, "clone 1 64 1 2 64 1 10 68 1 strict"),
            Some((true, 2))
        );

        // Overlap is refused in normal mode only.
        assert_eq!(run(&server, "clone 1 64 1 2 64 1 2 64 1"), Some((false, 0)));
        // Forced onto itself, every cell still goes through the barrier pass and counts.
        assert_eq!(
            run(&server, "clone 1 64 1 2 64 1 1 64 1 replace force"),
            Some((true, 2))
        );
        assert_eq!(block_at(&first, BlockPos::new(1, 64, 1)), "stone");

        // masked and filtered.
        assert_eq!(
            run(&server, "clone 1 64 1 3 64 1 20 64 1 masked"),
            Some((true, 2))
        );
        assert!(first.get_block_state(BlockPos::new(22, 64, 1)).is_air());
        assert_eq!(
            run(&server, "clone 1 64 1 2 64 1 20 70 1 filtered dirt"),
            Some((true, 1))
        );
        assert_eq!(block_at(&first, BlockPos::new(21, 70, 1)), "dirt");

        // move clears the source.
        assert_eq!(
            run(&server, "clone 10 64 1 11 64 1 30 64 1 replace move"),
            Some((true, 2))
        );
        assert!(first.get_block_state(BlockPos::new(10, 64, 1)).is_air());
        assert_eq!(block_at(&first, BlockPos::new(30, 64, 1)), "stone");

        // Between worlds, both directions, with the dimension spelled relative to the domain.
        assert_eq!(
            run(&server, "clone 1 64 1 2 64 1 to other 5 64 5"),
            Some((true, 2))
        );
        assert_eq!(block_at(&second, BlockPos::new(5, 64, 5)), "stone");
        assert_eq!(block_at(&second, BlockPos::new(6, 64, 5)), "dirt");
        assert_eq!(
            run(&server, "clone from other 5 64 5 6 64 5 40 64 5"),
            Some((true, 2))
        );
        assert_eq!(block_at(&first, BlockPos::new(41, 64, 5)), "dirt");
        assert_eq!(
            run(&server, "clone from other 5 64 5 6 64 5 to other 5 64 5"),
            Some((false, 0)),
            "same world: overlap is refused"
        );
        assert_eq!(
            run(
                &server,
                "clone from other 5 64 5 6 64 5 to other 5 64 5 replace force"
            ),
            Some((true, 2))
        );
        // An unknown dimension and an unloaded position do not run.
        assert_eq!(
            run(&server, "clone 1 64 1 2 64 1 to nowhere 5 64 5"),
            Some((false, 0))
        );
        assert_eq!(
            run(&server, "clone 1 64 1 2 64 1 500 64 500"),
            Some((false, 0))
        );
        assert_eq!(run(&server, "clone 1 64 1 2 64 1"), None);
    });
}

#[test]
fn fillbiome_command_changes_and_filters_biomes() {
    with_worlds("region_fillbiome", |fixture| {
        let Fixture { server, first, .. } = fixture;
        let biome_of = |pos: BlockPos| -> u16 {
            first
                .chunk_map
                .with_full_chunk(ChunkPos::from_block_pos(pos), |chunk| {
                    let index = ((pos.y() - chunk.min_y()) >> 4) as usize;
                    chunk.sections().sections[index].read().biomes.get(
                        ((pos.x() & 15) >> 2) as usize,
                        (((pos.y() - chunk.min_y()) & 15) >> 2) as usize,
                        ((pos.z() & 15) >> 2) as usize,
                    )
                })
                .unwrap_or(u16::MAX)
        };
        use steel_registry::RegistryEntry as _;
        let desert = vanilla_biomes::DESERT.id() as u16;
        let jungle = vanilla_biomes::JUNGLE.id() as u16;

        assert_eq!(
            run(&server, "fillbiome 0 64 0 7 64 3 minecraft:desert"),
            Some((true, 2))
        );
        assert_eq!(biome_of(BlockPos::new(0, 64, 0)), desert);
        assert_eq!(biome_of(BlockPos::new(4, 64, 0)), desert);
        assert_ne!(biome_of(BlockPos::new(8, 64, 0)), desert);

        // `replace` takes a biome or a tag; the main argument takes no tag.
        assert_eq!(
            run(&server, "fillbiome 0 64 0 7 64 3 jungle replace desert"),
            Some((true, 2))
        );
        assert_eq!(biome_of(BlockPos::new(0, 64, 0)), jungle);
        assert_eq!(
            run(&server, "fillbiome 0 64 0 7 64 3 desert replace desert"),
            Some((false, 0))
        );
        assert_eq!(
            run(
                &server,
                "fillbiome 0 64 0 3 64 3 plains replace #minecraft:is_overworld"
            ),
            Some((true, 1))
        );
        assert_eq!(
            run(&server, "fillbiome 0 64 0 3 64 3 #minecraft:is_overworld"),
            None
        );
        // Same biome everywhere is a failure; so is an unloaded corner.
        assert_eq!(
            run(&server, "fillbiome 0 64 0 3 64 3 plains"),
            Some((false, 0))
        );
        assert_eq!(
            run(&server, "fillbiome 0 64 0 900 64 3 plains"),
            Some((false, 0))
        );
    });
}

#[test]
fn forceload_command_adds_queries_lists_and_removes() {
    with_worlds("region_forceload", |fixture| {
        let Fixture { server, first, .. } = fixture;
        // The list form reports "none" as a failure message but still returns 0 as a success.
        assert_eq!(run(&server, "forceload query"), Some((true, 0)));
        assert_eq!(run(&server, "forceload query 0 0"), Some((false, 0)));

        assert_eq!(run(&server, "forceload add 0 0"), Some((true, 1)));
        assert_eq!(run(&server, "forceload add 0 0"), Some((false, 0)));
        assert_eq!(run(&server, "forceload add 0 0 40 15"), Some((true, 2)));
        assert_eq!(first.chunk_map.forced_chunks().len(), 3);
        assert_eq!(run(&server, "forceload query 20 3"), Some((true, 1)));
        assert_eq!(run(&server, "forceload query 100 3"), Some((false, 0)));
        assert_eq!(run(&server, "forceload query"), Some((true, 3)));

        assert_eq!(run(&server, "forceload remove 16 0"), Some((true, 1)));
        assert_eq!(run(&server, "forceload remove 16 0"), Some((false, 0)));
        assert_eq!(
            first.chunk_map.forced_chunks(),
            vec![ChunkPos::new(0, 0), ChunkPos::new(2, 0)]
        );
        assert_eq!(run(&server, "forceload remove all"), Some((true, 0)));
        assert!(first.chunk_map.forced_chunks().is_empty());

        // The limit, the world edge, and malformed columns.
        assert_eq!(run(&server, "forceload add 0 0 300 300"), Some((false, 0)));
        assert_eq!(run(&server, "forceload add 30000000 0"), Some((false, 0)));
        assert_eq!(run(&server, "forceload add 0"), None);
        assert_eq!(run(&server, "forceload add 0 0.5"), None);
        assert!(first.chunk_map.forced_chunks().is_empty());
        let _ = (
            vanilla_blocks::STONE.default_state(),
            UpdateFlags::UPDATE_NONE,
        );
    });
}

#[test]
fn the_three_commands_are_registered_with_vanillas_branches() {
    with_worlds("region_graph", |fixture| {
        let dispatcher = fixture.server.command_dispatcher.read();
        let root = dispatcher.root();
        let Some(roots) = dispatcher.children(root) else {
            panic!("root has children");
        };
        let named = |name: &str| {
            roots
                .iter()
                .copied()
                .find(|id| dispatcher.node(*id).is_some_and(|node| node.name() == name))
        };
        for name in ["clone", "fillbiome", "forceload"] {
            assert!(named(name).is_some(), "{name} should be registered");
        }
        let child_names = |parent| {
            dispatcher
                .children(parent)
                .into_iter()
                .flatten()
                .filter_map(|id| dispatcher.node(*id).map(|node| node.name().to_owned()))
                .collect::<Vec<_>>()
        };
        let Some(forceload) = named("forceload") else {
            panic!("forceload is registered");
        };
        assert_eq!(child_names(forceload), ["add", "remove", "query"]);
        let Some(clone) = named("clone") else {
            panic!("clone is registered");
        };
        assert_eq!(child_names(clone), ["begin", "from"]);
    });
}
