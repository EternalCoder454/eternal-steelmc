//! Vanilla `/data` command: reading and editing block entity, entity and
//! command-storage NBT.

use std::io::Cursor;

use simdnbt::{
    borrow::read_compound as read_borrowed_compound,
    owned::{NbtCompound, NbtList, NbtTag},
};
use steel_utils::{
    BlockPos, Identifier,
    nbt::{
        NbtPath, NbtPathMutationError, NbtPathUpdateError, merge_nbt_compounds,
        nbt_compounds_equal, nbt_list_values, to_canonical_snbt,
    },
    translations,
};
use text_components::TextComponent;

use super::{
    super::{
        brigadier::{ArgumentType, CommandNodeBuilder, CommandSyntaxError},
        execution::{
            CommandSource, SteelArgumentType, SteelCommandContext, SteelCommandRuntime, argument,
            literal, nbt_tag,
        },
        registration::CommandRegistration,
    },
    execute::loaded_block_position,
};
use crate::{block_entity::SharedBlockEntity, entity::SharedEntity};

type Builder = CommandNodeBuilder<CommandSource, SteelCommandRuntime>;
type Context<'a> = &'a SteelCommandContext<CommandSource>;

/// Vanilla's maximum NBT nesting depth for command-written data.
const MAX_NBT_DEPTH: usize = 512;

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("data"), |_| command())
}

fn command() -> Builder {
    let mut merge = literal("merge");
    let mut get = literal("get");
    let mut remove = literal("remove");
    let mut modify = literal("modify");
    for kind in Kind::ALL {
        merge = merge.then(kind.provider(Role::Target, |node| {
            node.then(
                argument("nbt", SteelArgumentType::compound_tag())
                    .executes(move |context| merge_data(context, kind)),
            )
        }));
        get = get.then(kind.provider(Role::Source, |node| {
            node.executes(move |context| get_data(context, kind)).then(
                argument("path", SteelArgumentType::nbt_path())
                    .executes(move |context| get_path(context, kind))
                    .then(
                        argument("scale", ArgumentType::double(f64::MIN, f64::MAX))
                            .executes(move |context| get_scaled(context, kind)),
                    ),
            )
        }));
        remove = remove.then(kind.provider(Role::Target, |node| {
            node.then(
                argument("path", SteelArgumentType::nbt_path())
                    .executes(move |context| remove_data(context, kind)),
            )
        }));
        modify =
            modify.then(kind.provider(Role::Target, |node| node.then(modify_operations(kind))));
    }
    literal("data")
        .then(merge)
        .then(get)
        .then(remove)
        .then(modify)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Block,
    Entity,
    Storage,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Role {
    Target,
    Source,
}

impl Kind {
    const ALL: [Self; 3] = [Self::Block, Self::Entity, Self::Storage];

    const fn literal_name(self) -> &'static str {
        match self {
            Self::Block => "block",
            Self::Entity => "entity",
            Self::Storage => "storage",
        }
    }

    const fn argument_name(self, role: Role) -> &'static str {
        match (self, role) {
            (Self::Block, Role::Target) => "targetPos",
            (Self::Block, Role::Source) => "sourcePos",
            (Self::Entity | Self::Storage, Role::Target) => "target",
            (Self::Entity | Self::Storage, Role::Source) => "source",
        }
    }

    /// Builds `<literal> <argument>` and lets `configure` attach what follows the argument.
    fn provider(self, role: Role, configure: impl FnOnce(Builder) -> Builder) -> Builder {
        let argument_type = match self {
            Self::Block => SteelArgumentType::block_pos(),
            Self::Entity => SteelArgumentType::entity(),
            Self::Storage => SteelArgumentType::storage_key(),
        };
        literal(self.literal_name())
            .then(configure(argument(self.argument_name(role), argument_type)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ModifyOp {
    Append,
    Insert,
    Merge,
    Prepend,
    Set,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceKind {
    Value,
    From(Kind),
    Text(Kind),
}

fn modify_operations(target: Kind) -> Builder {
    let mut path = argument("targetPath", SteelArgumentType::nbt_path());
    for (name, op) in [
        ("append", ModifyOp::Append),
        ("insert", ModifyOp::Insert),
        ("merge", ModifyOp::Merge),
        ("prepend", ModifyOp::Prepend),
        ("set", ModifyOp::Set),
    ] {
        let node = if op == ModifyOp::Insert {
            literal(name).then(modify_sources(
                target,
                op,
                argument("index", ArgumentType::integer(i32::MIN, i32::MAX)),
            ))
        } else {
            modify_sources(target, op, literal(name))
        };
        path = path.then(node);
    }
    path
}

fn modify_sources(target: Kind, op: ModifyOp, root: Builder) -> Builder {
    let mut from = literal("from");
    let mut text = literal("string");
    for source in Kind::ALL {
        from = from.then(source.provider(Role::Source, |node| {
            source_nodes(
                node,
                move |context| modify_data(context, target, op, SourceKind::From(source)),
                false,
            )
        }));
        text = text.then(source.provider(Role::Source, |node| {
            source_nodes(
                node,
                move |context| modify_data(context, target, op, SourceKind::Text(source)),
                true,
            )
        }));
    }
    root.then(from).then(text).then(
        literal("value").then(
            argument("value", nbt_tag())
                .executes(move |context| modify_data(context, target, op, SourceKind::Value)),
        ),
    )
}

/// The provider argument is itself executable (the whole compound is the
/// source); `sourcePath` narrows it and `string` adds `start`/`end` slicing.
fn source_nodes(
    provider: Builder,
    run: impl Fn(Context<'_>) -> Result<i32, CommandSyntaxError> + Clone + Send + Sync + 'static,
    text: bool,
) -> Builder {
    let mut path = argument("sourcePath", SteelArgumentType::nbt_path()).executes(run.clone());
    if text {
        let end = argument("end", ArgumentType::integer(i32::MIN, i32::MAX)).executes(run.clone());
        let start = argument("start", ArgumentType::integer(i32::MIN, i32::MAX))
            .executes(run.clone())
            .then(end);
        path = path.then(start);
    }
    provider.executes(run).then(path)
}

// ---------------------------------------------------------------------------
// Accessors
// ---------------------------------------------------------------------------

/// A resolved `/data` target or source.
enum Accessor {
    Block {
        pos: BlockPos,
        entity: SharedBlockEntity,
    },
    Entity(SharedEntity),
    Storage(Identifier),
}

impl Accessor {
    fn resolve(context: Context<'_>, kind: Kind, role: Role) -> Result<Self, CommandSyntaxError> {
        let name = kind.argument_name(role);
        match kind {
            Kind::Block => {
                let pos = loaded_block_position(context, name)?;
                let entity = context
                    .source()
                    .world()
                    .get_block_entity(pos)
                    .ok_or_else(|| {
                        CommandSyntaxError::dynamic(&translations::COMMANDS_DATA_BLOCK_INVALID)
                    })?;
                Ok(Self::Block { pos, entity })
            }
            Kind::Entity => Ok(Self::Entity(context.entity(name)?)),
            Kind::Storage => {
                let key = context.identifier(name)?.clone();
                storage(context)?;
                Ok(Self::Storage(key))
            }
        }
    }

    fn data(&self, context: Context<'_>) -> Result<NbtCompound, CommandSyntaxError> {
        Ok(match self {
            Self::Block { entity, .. } => entity.save_with_full_metadata(),
            Self::Entity(entity) => entity.nbt_for_data_compare(),
            Self::Storage(key) => storage(context)?.get(key),
        })
    }

    fn set_data(&self, context: Context<'_>, data: NbtCompound) -> Result<(), CommandSyntaxError> {
        match self {
            Self::Block { pos, entity } => {
                let bytes = to_bytes(&data);
                let borrowed = read_borrowed_compound(&mut Cursor::new(bytes.as_slice()))
                    .map_err(|_| invalid_nbt())?;
                entity.load_additional(&borrowed);
                entity.set_changed();
                context.source().world().send_block_updated(*pos);
            }
            Self::Entity(entity) => {
                if entity.as_player().is_some() {
                    return Err(CommandSyntaxError::dynamic(
                        &translations::COMMANDS_DATA_ENTITY_INVALID,
                    ));
                }
                // A live entity must move through the world's entity manager, so the
                // position is split off and applied with a teleport.
                let mut loadable = data.clone();
                let position = loadable.remove("Pos").and_then(|tag| {
                    let NbtTag::List(list) = &tag else {
                        return None;
                    };
                    let values = nbt_list_values(list);
                    let [x, y, z] = values.as_slice() else {
                        return None;
                    };
                    Some(glam::DVec3::new(
                        numeric_value(x)?,
                        numeric_value(y)?,
                        numeric_value(z)?,
                    ))
                });
                let bytes = to_bytes(&loadable);
                let borrowed = read_borrowed_compound(&mut Cursor::new(bytes.as_slice()))
                    .map_err(|_| invalid_nbt())?;
                // `apply_spawn_data` never touches the UUID, matching vanilla's UUID restore.
                entity.apply_spawn_data((&borrowed).into());
                if let Some(position) = position
                    && position.is_finite()
                    && position != entity.position()
                {
                    let _ = entity.teleport_to(position);
                }
            }
            Self::Storage(key) => storage(context)?.set(key.clone(), data),
        }
        Ok(())
    }

    fn modified_message(&self) -> TextComponent {
        match self {
            Self::Block { pos, .. } => translations::COMMANDS_DATA_BLOCK_MODIFIED
                .message([
                    pos.x().to_string(),
                    pos.y().to_string(),
                    pos.z().to_string(),
                ])
                .component(),
            Self::Entity(entity) => translations::COMMANDS_DATA_ENTITY_MODIFIED
                .message([entity.display_name()])
                .component(),
            Self::Storage(key) => translations::COMMANDS_DATA_STORAGE_MODIFIED
                .message([key.to_string()])
                .component(),
        }
    }

    fn query_message(&self, tag: &NbtTag) -> TextComponent {
        let pretty = TextComponent::nbt_display(tag.clone());
        match self {
            Self::Block { pos, .. } => translations::COMMANDS_DATA_BLOCK_QUERY
                .message([
                    TextComponent::from(pos.x().to_string()),
                    TextComponent::from(pos.y().to_string()),
                    TextComponent::from(pos.z().to_string()),
                    pretty,
                ])
                .component(),
            Self::Entity(entity) => translations::COMMANDS_DATA_ENTITY_QUERY
                .message([entity.display_name(), pretty])
                .component(),
            Self::Storage(key) => translations::COMMANDS_DATA_STORAGE_QUERY
                .message([TextComponent::from(key.to_string()), pretty])
                .component(),
        }
    }

    fn scaled_message(&self, path: &NbtPath, scale: f64, result: i32) -> TextComponent {
        let path = TextComponent::from(path.as_str().to_owned());
        let scale = TextComponent::from(format!("{scale:.2}"));
        let result = TextComponent::from(result.to_string());
        match self {
            Self::Block { pos, .. } => translations::COMMANDS_DATA_BLOCK_GET
                .message([
                    path,
                    TextComponent::from(pos.x().to_string()),
                    TextComponent::from(pos.y().to_string()),
                    TextComponent::from(pos.z().to_string()),
                    scale,
                    result,
                ])
                .component(),
            Self::Entity(entity) => translations::COMMANDS_DATA_ENTITY_GET
                .message([path, entity.display_name(), scale, result])
                .component(),
            Self::Storage(key) => translations::COMMANDS_DATA_STORAGE_GET
                .message([path, TextComponent::from(key.to_string()), scale, result])
                .component(),
        }
    }
}

fn storage<'a>(
    context: Context<'a>,
) -> Result<&'a crate::command::storage::CommandStorage, CommandSyntaxError> {
    let source = context.source();
    source
        .server()
        .command_storage
        .get(source.world().domain())
        .ok_or_else(|| {
            CommandSyntaxError::dynamic(format!(
                "Domain '{}' has no command storage",
                source.world().domain()
            ))
        })
}

fn to_bytes(data: &NbtCompound) -> Vec<u8> {
    let mut bytes = Vec::new();
    data.write(&mut bytes);
    bytes
}

fn invalid_nbt() -> CommandSyntaxError {
    CommandSyntaxError::dynamic("Resulting NBT could not be read back")
}

// ---------------------------------------------------------------------------
// Errors shared by the subcommands
// ---------------------------------------------------------------------------

fn merge_unchanged() -> CommandSyntaxError {
    CommandSyntaxError::dynamic(&translations::COMMANDS_DATA_MERGE_FAILED)
}

fn nothing_found(path: &str) -> CommandSyntaxError {
    CommandSyntaxError::dynamic(
        translations::ARGUMENTS_NBTPATH_NOTHING_FOUND
            .message([path.to_owned()])
            .component(),
    )
}

fn too_deep() -> CommandSyntaxError {
    CommandSyntaxError::dynamic(&translations::ARGUMENTS_NBTPATH_TOO_DEEP)
}

fn tag_text(tag: &NbtTag) -> String {
    to_canonical_snbt(tag).unwrap_or_else(|| "?".to_owned())
}

/// Vanilla `NbtPath.isTooDeep`: nesting at or beyond [`MAX_NBT_DEPTH`].
fn is_too_deep(tag: &NbtTag, depth: usize) -> bool {
    if depth > MAX_NBT_DEPTH {
        return true;
    }
    match tag {
        NbtTag::Compound(compound) => compound
            .iter()
            .any(|(_, child)| is_too_deep(child, depth + 1)),
        NbtTag::List(list) => nbt_list_values(list)
            .iter()
            .any(|child| is_too_deep(child, depth + 1)),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// merge / remove
// ---------------------------------------------------------------------------

fn merge_data(context: Context<'_>, kind: Kind) -> Result<i32, CommandSyntaxError> {
    let accessor = Accessor::resolve(context, kind, Role::Target)?;
    let patch = context.compound_tag("nbt")?;
    if is_too_deep(&NbtTag::Compound(patch.clone()), 0) {
        return Err(too_deep());
    }
    let data = accessor.data(context)?;
    let mut merged = data.clone();
    merge_nbt_compounds(&mut merged, patch);
    if nbt_compounds_equal(&data, &merged) {
        return Err(merge_unchanged());
    }
    accessor.set_data(context, merged)?;
    context
        .source()
        .send_success(&accessor.modified_message(), true);
    Ok(1)
}

fn remove_data(context: Context<'_>, kind: Kind) -> Result<i32, CommandSyntaxError> {
    let accessor = Accessor::resolve(context, kind, Role::Target)?;
    let path = context.nbt_path("path")?;
    let mut root = NbtTag::Compound(accessor.data(context)?);
    if path.remove(&mut root) == 0 {
        return Err(merge_unchanged());
    }
    accessor.set_data(context, into_compound(root))?;
    context
        .source()
        .send_success(&accessor.modified_message(), true);
    Ok(1)
}

fn into_compound(tag: NbtTag) -> NbtCompound {
    match tag {
        NbtTag::Compound(compound) => compound,
        _ => NbtCompound::new(),
    }
}

// ---------------------------------------------------------------------------
// get
// ---------------------------------------------------------------------------

fn get_data(context: Context<'_>, kind: Kind) -> Result<i32, CommandSyntaxError> {
    let accessor = Accessor::resolve(context, kind, Role::Source)?;
    let data = accessor.data(context)?;
    context
        .source()
        .send_success(&accessor.query_message(&NbtTag::Compound(data)), false);
    Ok(1)
}

/// Vanilla `getSingleTag`: one match, or the "nothing found"/"multiple" error.
fn single_tag(path: &NbtPath, root: &NbtTag) -> Result<NbtTag, CommandSyntaxError> {
    let mut tags = path
        .try_get(root)
        .map_err(|prefix| nothing_found(&prefix))?;
    if tags.len() > 1 {
        return Err(CommandSyntaxError::dynamic(
            &translations::COMMANDS_DATA_GET_MULTIPLE,
        ));
    }
    Ok(tags.remove(0))
}

fn get_path(context: Context<'_>, kind: Kind) -> Result<i32, CommandSyntaxError> {
    let accessor = Accessor::resolve(context, kind, Role::Source)?;
    let path = context.nbt_path("path")?;
    let root = NbtTag::Compound(accessor.data(context)?);
    let tag = single_tag(path, &root)?;
    let result = match &tag {
        NbtTag::String(text) => text.to_str().encode_utf16().count() as i32,
        NbtTag::Compound(compound) => compound.len() as i32,
        NbtTag::List(list) => nbt_list_values(list).len() as i32,
        NbtTag::ByteArray(values) => values.len() as i32,
        NbtTag::IntArray(values) => values.len() as i32,
        NbtTag::LongArray(values) => values.len() as i32,
        numeric => floor_to_int(numeric_value(numeric).unwrap_or(0.0)),
    };
    context
        .source()
        .send_success(&accessor.query_message(&tag), false);
    Ok(result)
}

fn get_scaled(context: Context<'_>, kind: Kind) -> Result<i32, CommandSyntaxError> {
    let accessor = Accessor::resolve(context, kind, Role::Source)?;
    let path = context.nbt_path("path")?;
    let scale = context.double("scale")?;
    let root = NbtTag::Compound(accessor.data(context)?);
    let tag = single_tag(path, &root)?;
    let Some(value) = numeric_value(&tag) else {
        return Err(CommandSyntaxError::dynamic(
            translations::COMMANDS_DATA_GET_INVALID
                .message([path.as_str().to_owned()])
                .component(),
        ));
    };
    let result = floor_to_int(value * scale);
    context
        .source()
        .send_success(&accessor.scaled_message(path, scale, result), false);
    Ok(result)
}

fn numeric_value(tag: &NbtTag) -> Option<f64> {
    match tag {
        NbtTag::Byte(value) => Some(f64::from(*value)),
        NbtTag::Short(value) => Some(f64::from(*value)),
        NbtTag::Int(value) => Some(f64::from(*value)),
        NbtTag::Long(value) => Some(*value as f64),
        NbtTag::Float(value) => Some(f64::from(*value)),
        NbtTag::Double(value) => Some(*value),
        _ => None,
    }
}

/// Vanilla `Mth.floor(double)`: `(int) value`, minus one when that rounded up.
fn floor_to_int(value: f64) -> i32 {
    let truncated = value as i32;
    if value < f64::from(truncated) {
        truncated.wrapping_sub(1)
    } else {
        truncated
    }
}

// ---------------------------------------------------------------------------
// modify
// ---------------------------------------------------------------------------

/// A failure while applying a `modify` operation to one target tag.
#[derive(Debug)]
enum ModifyError {
    ExpectedList(NbtTag),
    ExpectedObject(NbtTag),
    InvalidIndex(i64),
}

impl ModifyError {
    fn into_command_error(self) -> CommandSyntaxError {
        let message = match self {
            Self::ExpectedList(tag) => translations::COMMANDS_DATA_MODIFY_EXPECTED_LIST
                .message([tag_text(&tag)])
                .component(),
            Self::ExpectedObject(tag) => translations::COMMANDS_DATA_MODIFY_EXPECTED_OBJECT
                .message([tag_text(&tag)])
                .component(),
            Self::InvalidIndex(index) => translations::COMMANDS_DATA_MODIFY_INVALID_INDEX
                .message([index.to_string()])
                .component(),
        };
        CommandSyntaxError::dynamic(message)
    }
}

fn modify_data(
    context: Context<'_>,
    target_kind: Kind,
    op: ModifyOp,
    source_kind: SourceKind,
) -> Result<i32, CommandSyntaxError> {
    let target = Accessor::resolve(context, target_kind, Role::Target)?;
    let target_path = context.nbt_path("targetPath")?;
    let sources = resolve_sources(context, source_kind)?;
    let mut root = NbtTag::Compound(target.data(context)?);
    let changed = apply_modification(context, op, &mut root, target_path, &sources)?;
    if changed == 0 {
        return Err(merge_unchanged());
    }
    target.set_data(context, into_compound(root))?;
    context
        .source()
        .send_success(&target.modified_message(), true);
    Ok(i32::try_from(changed).unwrap_or(i32::MAX))
}

fn resolve_sources(
    context: Context<'_>,
    source: SourceKind,
) -> Result<Vec<NbtTag>, CommandSyntaxError> {
    match source {
        SourceKind::Value => Ok(vec![context.nbt_tag("value")?.clone()]),
        SourceKind::From(kind) => source_tags(context, kind),
        SourceKind::Text(kind) => {
            let tags = source_tags(context, kind)?;
            let has_start = context.argument("start").is_ok();
            let start = if has_start {
                context.integer("start")?
            } else {
                0
            };
            let end = context
                .argument("end")
                .is_ok()
                .then(|| context.integer("end"))
                .transpose()?;
            tags.iter()
                .map(|tag| {
                    let text = tag_as_text(tag)?;
                    let text = match (has_start, end) {
                        (false, _) => text,
                        (true, None) => substring(&text, start, None)?,
                        (true, Some(end)) => substring(&text, start, Some(end))?,
                    };
                    Ok(NbtTag::String(text.as_str().into()))
                })
                .collect()
        }
    }
}

fn source_tags(context: Context<'_>, kind: Kind) -> Result<Vec<NbtTag>, CommandSyntaxError> {
    let accessor = Accessor::resolve(context, kind, Role::Source)?;
    let root = NbtTag::Compound(accessor.data(context)?);
    if context.argument("sourcePath").is_err() {
        return Ok(vec![root]);
    }
    let path = context.nbt_path("sourcePath")?;
    path.try_get(&root).map_err(|prefix| nothing_found(&prefix))
}

/// Vanilla `Tag.asString()`: strings and numbers have a text form, containers do not.
fn tag_as_text(tag: &NbtTag) -> Result<String, CommandSyntaxError> {
    Ok(match tag {
        NbtTag::String(text) => text.to_str().into_owned(),
        NbtTag::Byte(value) => value.to_string(),
        NbtTag::Short(value) => value.to_string(),
        NbtTag::Int(value) => value.to_string(),
        NbtTag::Long(value) => value.to_string(),
        NbtTag::Float(value) => steel_utils::java::float_to_string(*value),
        NbtTag::Double(value) => steel_utils::java::double_to_string(*value),
        other => {
            return Err(CommandSyntaxError::dynamic(
                translations::COMMANDS_DATA_MODIFY_EXPECTED_VALUE
                    .message([tag_text(other)])
                    .component(),
            ));
        }
    })
}

/// Vanilla `DataCommands.substring`: negative indices count from the end, and
/// positions are UTF-16 code units like Java's `String`.
fn substring(text: &str, start: i32, end: Option<i32>) -> Result<String, CommandSyntaxError> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let length = units.len() as i64;
    let offset = |index: i32| {
        if index >= 0 {
            i64::from(index)
        } else {
            length + i64::from(index)
        }
    };
    let begin = offset(start);
    let finish = end.map_or(length, offset);
    if begin < 0 || finish > length || begin > finish {
        return Err(CommandSyntaxError::dynamic(
            translations::COMMANDS_DATA_MODIFY_INVALID_SUBSTRING
                .message([begin.to_string(), finish.to_string()])
                .component(),
        ));
    }
    Ok(String::from_utf16_lossy(
        &units[begin as usize..finish as usize],
    ))
}

fn apply_modification(
    context: Context<'_>,
    op: ModifyOp,
    root: &mut NbtTag,
    path: &NbtPath,
    sources: &[NbtTag],
) -> Result<usize, CommandSyntaxError> {
    match op {
        ModifyOp::Set => {
            let Some(value) = sources.last() else {
                return Err(merge_unchanged());
            };
            path.set(root, value.clone())
                .map_err(|error| path_error(&error, path))
        }
        ModifyOp::Merge => {
            let mut changed = 0;
            path.update(root, &NbtTag::Compound(NbtCompound::new()), |target| {
                let NbtTag::Compound(compound) = target else {
                    return Err(ModifyError::ExpectedObject(target.clone()));
                };
                let before = compound.clone();
                for source in sources {
                    let NbtTag::Compound(patch) = source else {
                        return Err(ModifyError::ExpectedObject(source.clone()));
                    };
                    merge_nbt_compounds(compound, patch);
                }
                if !nbt_compounds_equal(&before, compound) {
                    changed += 1;
                }
                Ok(())
            })
            .map_err(update_error)?;
            Ok(changed)
        }
        ModifyOp::Append | ModifyOp::Prepend | ModifyOp::Insert => {
            let index = match op {
                ModifyOp::Append => -1,
                ModifyOp::Prepend => 0,
                _ => context.integer("index")?,
            };
            let mut changed = 0;
            path.update(root, &NbtTag::List(NbtList::Empty), |target| {
                if insert_into_collection(target, index, sources)? {
                    changed += 1;
                }
                Ok(())
            })
            .map_err(update_error)?;
            Ok(changed)
        }
    }
}

fn path_error(error: &NbtPathMutationError, path: &NbtPath) -> CommandSyntaxError {
    match error {
        NbtPathMutationError::NothingFound(prefix) => nothing_found(prefix),
        NbtPathMutationError::TooDeep => {
            let _ = path;
            too_deep()
        }
    }
}

fn update_error(error: NbtPathUpdateError<ModifyError>) -> CommandSyntaxError {
    match error {
        NbtPathUpdateError::Path(NbtPathMutationError::NothingFound(prefix)) => {
            nothing_found(&prefix)
        }
        NbtPathUpdateError::Path(NbtPathMutationError::TooDeep) => too_deep(),
        NbtPathUpdateError::Visitor(error) => error.into_command_error(),
    }
}

/// Vanilla `NbtPath.insert` for one target collection. Returns whether it changed.
fn insert_into_collection(
    target: &mut NbtTag,
    index: i32,
    sources: &[NbtTag],
) -> Result<bool, ModifyError> {
    let Some(length) = (match target {
        NbtTag::List(list) => Some(nbt_list_values(list).len()),
        NbtTag::ByteArray(values) => Some(values.len()),
        NbtTag::IntArray(values) => Some(values.len()),
        NbtTag::LongArray(values) => Some(values.len()),
        _ => None,
    }) else {
        return Err(ModifyError::ExpectedList(target.clone()));
    };
    let mut position = if index < 0 {
        length as i64 + i64::from(index) + 1
    } else {
        i64::from(index)
    };
    let mut changed = false;
    for source in sources {
        let inserted = match target {
            NbtTag::List(list) => {
                let mut elements = nbt_list_values(list);
                if position < 0 || position as usize > elements.len() {
                    return Err(ModifyError::InvalidIndex(position));
                }
                elements.insert(position as usize, source.clone());
                *list = NbtList::from(elements);
                true
            }
            NbtTag::ByteArray(values) => {
                insert_number(values, position, source, |value| value as u8)?
            }
            NbtTag::IntArray(values) => {
                insert_number(values, position, source, |value| value as i32)?
            }
            NbtTag::LongArray(values) => insert_number(values, position, source, |value| value)?,
            _ => false,
        };
        if inserted {
            position += 1;
            changed = true;
        }
    }
    Ok(changed)
}

/// `ByteArrayTag`/`IntArrayTag`/`LongArrayTag.addTag`: numeric tags only.
fn insert_number<T>(
    values: &mut Vec<T>,
    position: i64,
    source: &NbtTag,
    convert: impl FnOnce(i64) -> T,
) -> Result<bool, ModifyError> {
    let Some(number) = numeric_value(source) else {
        return Ok(false);
    };
    if position < 0 || position as usize > values.len() {
        return Err(ModifyError::InvalidIndex(position));
    }
    let integral = match source {
        NbtTag::Long(value) => *value,
        _ => i64::from(floor_to_int(number)),
    };
    values.insert(position as usize, convert(integral));
    Ok(true)
}

#[cfg(test)]
mod tests {
    use steel_utils::nbt::{parse_nbt_path, parse_snbt};

    use super::*;

    fn compound(snbt: &str) -> NbtTag {
        parse_snbt(snbt).expect("snbt should parse")
    }

    #[test]
    fn floor_matches_java_semantics() {
        assert_eq!(floor_to_int(2.9), 2);
        assert_eq!(floor_to_int(-2.1), -3);
        assert_eq!(floor_to_int(-2.0), -2);
        assert_eq!(floor_to_int(f64::NAN), 0);
        assert_eq!(floor_to_int(1e20), i32::MAX);
    }

    #[test]
    fn substring_handles_negative_and_invalid_ranges() {
        assert_eq!(substring("hello", 1, None).as_deref().ok(), Some("ello"));
        assert_eq!(substring("hello", -3, None).as_deref().ok(), Some("llo"));
        assert_eq!(substring("hello", 1, Some(-1)).as_deref().ok(), Some("ell"));
        assert_eq!(substring("hello", 0, Some(0)).as_deref().ok(), Some(""));
        assert!(substring("hello", 3, Some(2)).is_err());
        assert!(substring("hello", 0, Some(9)).is_err());
        assert!(substring("hello", -9, None).is_err());
    }

    #[test]
    fn text_conversion_accepts_scalars_only() {
        assert_eq!(tag_as_text(&NbtTag::Int(7)).ok().as_deref(), Some("7"));
        assert_eq!(
            tag_as_text(&NbtTag::String("hi".into())).ok().as_deref(),
            Some("hi")
        );
        assert!(tag_as_text(&compound("{a:1}")).is_err());
    }

    #[test]
    fn append_prepend_and_insert_edit_lists() {
        let mut list = compound("[1,2,3]");
        let sources = [NbtTag::Int(9)];
        assert!(insert_into_collection(&mut list, -1, &sources).expect("append"));
        assert!(insert_into_collection(&mut list, 0, &sources).expect("prepend"));
        assert!(insert_into_collection(&mut list, 2, &sources).expect("insert"));
        let expected = compound("[9,1,9,2,3,9]");
        assert_eq!(tag_text(&list), tag_text(&expected));
        assert!(matches!(
            insert_into_collection(&mut list, 99, &sources),
            Err(ModifyError::InvalidIndex(99))
        ));
        let mut not_list = NbtTag::Int(1);
        assert!(matches!(
            insert_into_collection(&mut not_list, 0, &sources),
            Err(ModifyError::ExpectedList(_))
        ));
    }

    #[test]
    fn arrays_only_accept_numbers() {
        let mut array = NbtTag::IntArray(vec![1, 2]);
        assert!(insert_into_collection(&mut array, -1, &[NbtTag::Byte(5)]).expect("number"));
        assert!(
            !insert_into_collection(&mut array, -1, &[NbtTag::String("x".into())]).expect("text")
        );
        assert_eq!(array, NbtTag::IntArray(vec![1, 2, 5]));
    }

    #[test]
    fn remove_and_update_follow_vanilla_paths() {
        let mut root = compound("{a:{b:1,c:2},list:[{x:1},{x:2},{x:3}]}");
        let path = parse_nbt_path("a.b").expect("path");
        assert_eq!(path.remove(&mut root), 1);
        assert_eq!(path.remove(&mut root), 0);
        let path = parse_nbt_path("list[{x:2}]").expect("path");
        assert_eq!(path.remove(&mut root), 1);
        let path = parse_nbt_path("list[0]").expect("path");
        assert_eq!(path.remove(&mut root), 1);
        let path = parse_nbt_path("list[]").expect("path");
        assert_eq!(path.remove(&mut root), 1);
        assert_eq!(tag_text(&root), tag_text(&compound("{a:{c:2},list:[]}")));

        let mut root = compound("{}");
        let path = parse_nbt_path("fresh.items").expect("path");
        let mut visits = 0;
        path.update(&mut root, &NbtTag::List(NbtList::Empty), |tag| {
            visits += 1;
            *tag = NbtTag::Int(4);
            Ok::<(), ()>(())
        })
        .expect("update");
        assert_eq!(visits, 1);
        assert_eq!(tag_text(&root), tag_text(&compound("{fresh:{items:4}}")));
    }

    #[test]
    fn depth_limit_rejects_deeply_nested_values() {
        let mut tag = NbtTag::Int(1);
        for _ in 0..600 {
            let mut wrapper = NbtCompound::new();
            wrapper.insert("a", tag);
            tag = NbtTag::Compound(wrapper);
        }
        assert!(is_too_deep(&tag, 0));
        assert!(!is_too_deep(&compound("{a:{b:1}}"), 0));
    }
}
