//! Eternal: ignored timing harness for the heavy built-in commands.
//!
//! Run: `cargo test -p steel-core --release --lib command_perf -- --ignored --nocapture`.
//! Each line prints `name: ms` so a before/after comparison is a diff.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use glam::DVec3;
use steel_registry::{init_vanilla_registry, vanilla_blocks};
use steel_utils::{BlockPos, ChunkPos};
use tokio::runtime::Builder;

use super::{run_command, test_server};
use crate::{
    behavior::init_behaviors,
    command::{execution::CommandSource, sender::CommandSender},
    entity::init_entities,
    permission::PermissionSubjectIndex,
    test_support::{fresh_test_world, insert_ready_full_chunk},
};

const ENTITIES: usize = 4000;

fn timed(name: &str, run: impl FnOnce()) -> Duration {
    let started = Instant::now();
    run();
    let elapsed = started.elapsed();
    println!(
        "command_perf {name}: {:.2} ms",
        elapsed.as_secs_f64() * 1000.0
    );
    elapsed
}

#[test]
#[ignore = "benchmark: prints timings of the heavy commands"]
fn command_perf() {
    init_vanilla_registry();
    init_entities();
    init_behaviors();
    let world_fixture = fresh_test_world("command_perf");
    let world = &world_fixture.world;
    for cx in -6..6 {
        for cz in -6..6 {
            insert_ready_full_chunk(world, ChunkPos::new(cx, cz));
        }
    }
    let Ok(runtime) = Builder::new_current_thread().enable_all().build() else {
        panic!("test runtime should initialize");
    };
    runtime.block_on(async {
        let Ok(server) = test_server(Arc::clone(world), PermissionSubjectIndex::new()).await
        else {
            panic!("test server should initialize");
        };
        let source = || CommandSource::new(CommandSender::Console, Arc::clone(&server));
        let run = |command: &str| run_command(&server, source(), command);

        timed("summon x4000 (separate commands)", || {
            for i in 0..ENTITIES {
                let x = (i % 80) as f64 - 40.0;
                let z = ((i / 80) % 50) as f64 - 25.0;
                run(&format!("summon marker {x} 70 {z}"));
            }
        });
        let count = world.entity_manager().get_accessible_entities().len();
        println!("command_perf entities: {count}");

        timed("tag @e add t", || run("tag @e add t"));
        timed("effect give @e[type=marker] -- (skipped: markers are not living)", || {});
        timed("selector @e[type=marker,distance=..5,sort=nearest,limit=1] x200", || {
            for _ in 0..200 {
                run("execute positioned 0 70 0 if entity @e[type=marker,distance=..5,sort=nearest,limit=1]");
            }
        });
        timed("selector @e[tag=t,limit=1] x200", || {
            for _ in 0..200 {
                run("execute if entity @e[tag=t,limit=1]");
            }
        });
        timed("selector @e[type=marker,dx=3,dy=3,dz=3] x200", || {
            for _ in 0..200 {
                run("execute positioned 0 70 0 if entity @e[type=marker,dx=3,dy=3,dz=3]");
            }
        });
        timed("execute as @e at @s run setblock ~ ~ ~ stone", || {
            run("execute as @e at @s run setblock ~ ~ ~ stone");
        });
        timed("execute as @e at @s run tp @s ~ ~1 ~", || {
            run("execute as @e at @s run tp @s ~ ~1 ~");
        });
        timed("tp @e 0 80 0", || run("tp @e 0 80 0"));
        timed("setblock loop x4000", || {
            for i in 0..4000 {
                let (x, z) = (i % 64, i / 64);
                run(&format!("setblock {x} 65 {z} dirt"));
            }
        });
        timed("give console-less (skipped: needs player)", || {});
        timed("playsound x200 (no players)", || {
            for _ in 0..200 {
                run("playsound minecraft:entity.pig.ambient master @a 0 70 0");
            }
        });
        timed("time/weather x200", || {
            for _ in 0..100 {
                run("time set day");
                run("weather clear");
            }
        });
        timed("tab-complete x200", || {
            let dispatcher = server.command_dispatcher.read();
            for _ in 0..200 {
                let parse = dispatcher.parse("execute as @e[type=m", source());
                let _ = dispatcher.completion_suggestions(&parse);
                let parse = dispatcher.parse("s", source());
                let _ = dispatcher.completion_suggestions(&parse);
            }
        });
        timed("command tree build x20", || {
            let dispatcher = server.command_dispatcher.read();
            for _ in 0..20 {
                let packet = crate::command::command_tree_packet(&*dispatcher, &source());
                assert!(packet.is_ok());
            }
        });
        {
            let dispatcher = server.command_dispatcher.read();
            if let Ok(packet) = crate::command::command_tree_packet(&*dispatcher, &source()) {
                println!("command_perf command tree nodes: {}", packet.nodes.len());
            }
        }
        timed("kill @e", || run("kill @e"));
        let _ = (DVec3::ZERO, BlockPos::new(0, 0, 0), vanilla_blocks::STONE.default_state());
    });
}
