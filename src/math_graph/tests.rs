// SPDX-License-Identifier: GPL-3.0-only

use super::*;
use crate::legacy_preset::PRESET_VALUE_COUNT;
use std::{collections::BTreeMap, fs, sync::Arc};

fn port(name: &str, shape: PortShape) -> Port {
    Port {
        id: Id::new_v4(),
        name: name.into(),
        shape,
    }
}

fn group(tree: Id) -> Node {
    Node {
        id: Id::new_v4(),
        name: "Group".into(),
        kind: NodeKind::Group { tree },
    }
}

fn put(session: &mut ProjectSession, trees: impl IntoIterator<Item = NodeTree>) {
    session
        .transact(session.revision(), trees.into_iter().map(Edit::PutTree))
        .unwrap();
}

fn fixture() -> (NodeTree, NodeTree, NodeTree) {
    let mut leaf = NodeTree::new("Leaf");
    let input = port("Input", PortShape::Scalar);
    let output = port("Output", PortShape::Scalar);
    leaf.links.push(Link {
        from: Endpoint::Input { port: input.id },
        to: Endpoint::Output { port: output.id },
    });
    leaf.tests.push(MathCase {
        id: Id::new_v4(),
        name: "Pass through".into(),
        inputs: [(input.id, serde_json::json!(0.125))].into(),
        parameters: BTreeMap::new(),
        expected: [(output.id, serde_json::json!(0.125))].into(),
        precision: None,
        tolerance: None,
    });
    leaf.interface = Interface {
        inputs: vec![input],
        outputs: vec![output],
    };
    let mut middle = NodeTree::new("Group of leaf");
    middle.nodes.push(group(leaf.id));
    let mut root = NodeTree::new("Two shared instances");
    root.nodes.extend([group(middle.id), group(middle.id)]);
    (leaf, middle, root)
}

#[test]
fn only_changes_to_the_render_graph_invalidate_its_snapshot() {
    let [root, mut leaf] = ReferenceField::AmazingSurface.create();
    let mut unrelated = NodeTree::new("Unrelated");
    let root_id = root.id;
    let group_id = root.nodes[0].id;
    let mut session = ProjectSession::new(Project::new("Render graph"));
    put(&mut session, [leaf.clone(), root, unrelated.clone()]);
    session.transact(session.revision(), [Edit::SelectRenderTree(Some(root_id))]).unwrap();
    let original = session.snapshot();

    unrelated.name = "Renamed".into();
    session.transact(session.revision(), [
        Edit::SetNodePosition { tree: root_id, node: group_id, position: [10.0, 20.0] },
        Edit::PutTree(unrelated),
    ]).unwrap();
    assert!(original.has_same_render_graph(session.project()));

    leaf.name = "Edited dependency".into();
    put(&mut session, [leaf]);
    assert!(!original.has_same_render_graph(session.project()));
}

#[test]
fn project_round_trip_includes_nested_groups_cases_and_area_layout() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("source.menger");
    let mut session = ProjectSession::new(Project::new("Round trip"));
    let (leaf, middle, root) = fixture();
    let graph = root.id;
    let group_instance = root.nodes[0].id;
    put(&mut session, [leaf, middle, root]);
    let mut first = Area::new(EditorKind::NodeEditor);
    first.node_view = Some(NodeView {
        pinned_tree: Some(graph),
        group_path: vec![group_instance],
        zoom: 1.35,
        offset: [-2.5, 80.0],
        selection: Vec::new(),
        panel_widths: [Some(146.0), Some(190.0)],
        hidden_panels: [false, true],
    });
    let mut second = Area::new(EditorKind::NodeEditor);
    second.node_view = Some(NodeView {
        pinned_tree: Some(graph),
        group_path: Vec::new(),
        zoom: 0.8,
        offset: [10.0, 0.0],
        selection: vec![group_instance],
        ..Default::default()
    });
    let workspace = Workspace {
        id: Id::new_v4(),
        name: "Nodes".into(),
        layout: Layout::Split {
            axis: SplitAxis::Horizontal,
            ratio: 0.37,
            first: Box::new(Layout::Area(Area::new(EditorKind::Viewport))),
            second: Box::new(Layout::Split {
                axis: SplitAxis::Vertical,
                ratio: 0.61,
                first: Box::new(Layout::Area(first)),
                second: Box::new(Layout::Area(second)),
            }),
        },
    };
    let workspace_id = workspace.id;
    session
        .transact(
            1,
            [
                Edit::PutWorkspace(workspace),
                Edit::SetActiveWorkspace(workspace_id),
            ],
        )
        .unwrap();
    session.project().save(&path).unwrap();

    let relocated = tempfile::tempdir().unwrap();
    let moved = relocated.path().join("renamed.menger");
    fs::copy(path, &moved).unwrap();
    assert_eq!(Project::open(moved).unwrap(), *session.project());
}

#[test]
fn structural_diagnostics_point_to_invalid_links() {
    let (mut leaf, mut middle, root) = fixture();
    let input = leaf.interface.inputs[0].id;
    let output = leaf.interface.outputs[0].id;
    let node = middle.nodes[0].id;
    let boolean = port("Boolean", PortShape::Boolean);
    middle.interface.inputs.push(boolean.clone());
    middle.nodes.push(middle.nodes[0].clone());
    middle.links = vec![
        Link {
            from: Endpoint::Input { port: boolean.id },
            to: Endpoint::Node { node, port: input },
        },
        Link {
            from: Endpoint::Node { node, port: output },
            to: Endpoint::Node { node, port: input },
        },
        Link {
            from: Endpoint::Node { node, port: input },
            to: Endpoint::Output { port: Id::new_v4() },
        },
    ];
    leaf.nodes.push(group(root.id));
    leaf.nodes.push(group(Id::new_v4()));
    let trees = [leaf, middle, root]
        .into_iter()
        .map(|tree| (tree.id, Arc::new(tree)))
        .collect();
    let diagnostics = validate_trees(&trees);
    for code in [
        ErrorCode::DuplicateId,
        ErrorCode::MissingTree,
        ErrorCode::MissingEndpoint,
        ErrorCode::InvalidDirection,
        ErrorCode::MultipleProducers,
        ErrorCode::IncompatiblePorts,
        ErrorCode::LocalCycle,
        ErrorCode::GroupCycle,
    ] {
        assert!(
            diagnostics.iter().any(|error| error.code == code),
            "{code:?}: {diagnostics:?}"
        );
    }
    let mismatch = diagnostics
        .iter()
        .find(|error| error.code == ErrorCode::IncompatiblePorts)
        .unwrap();
    assert_eq!(
        (
            mismatch.location.node,
            mismatch.location.port,
            mismatch.location.link
        ),
        (Some(node), Some(input), Some(0))
    );
}

#[test]
fn revisions_are_atomic_and_single_user_preserves_shared_subgroups() {
    let mut session = ProjectSession::new(Project::new("Transactions"));
    let (leaf, mut middle, root) = fixture();
    let first = root.nodes[0].id;
    let owner = root.id;
    put(&mut session, [leaf.clone(), middle.clone(), root]);
    let snapshot = session.snapshot();
    let copy = session
        .transact(1, [Edit::MakeSingleUser { owner, node: first }])
        .unwrap()
        .tree_results[0];
    let trees = session.project().trees();
    assert_eq!(trees[&copy].metadata.derived_from, Some(middle.id));
    assert_eq!(
        trees[&copy].nodes[0].kind,
        NodeKind::Group { tree: leaf.id }
    );
    assert_eq!(trees[&owner].nodes[0].kind, NodeKind::Group { tree: copy });
    assert_eq!(
        trees[&owner].nodes[1].kind,
        NodeKind::Group { tree: middle.id }
    );
    assert!(Arc::ptr_eq(&snapshot.trees()[&leaf.id], &trees[&leaf.id]));

    middle.name = "Edited original".into();
    let outcome = session.transact(
        2,
        [Edit::PutTree(middle.clone()), Edit::RemoveTree(leaf.id)],
    );
    assert!(matches!(outcome, Err(Error::InvalidGraph(_))));
    assert_eq!(session.revision(), 2);
    assert_ne!(session.project().trees()[&middle.id].name, middle.name);
    assert!(session.undo(2).unwrap());
    assert!(matches!(
        session.redo(2),
        Err(Error::Conflict { current: 3, .. })
    ));
    assert_eq!(*session.project(), *snapshot);
    assert!(session.redo(3).unwrap());
    assert!(session.project().trees().contains_key(&copy));
    assert_eq!(session.revision(), 4);
    assert!(session.undo(4).unwrap());
    put(&mut session, [middle]);
    assert!(!session.redo(6).unwrap());
}

#[test]
fn compatible_interface_changes_keep_existing_links_and_incompatible_changes_roll_back() {
    let mut session = ProjectSession::new(Project::new("Interfaces"));
    let (mut leaf, _, _) = fixture();
    let input = leaf.interface.inputs[0].id;
    let mut owner = NodeTree::new("Owner");
    owner
        .interface
        .inputs
        .push(port("Root input", PortShape::Scalar));
    owner.nodes.extend([group(leaf.id), group(leaf.id)]);
    owner.links.extend(owner.nodes.iter().map(|node| Link {
        from: Endpoint::Input {
            port: owner.interface.inputs[0].id,
        },
        to: Endpoint::Node {
            node: node.id,
            port: input,
        },
    }));
    put(&mut session, [leaf.clone(), owner.clone()]);
    leaf.interface.inputs[0].name = "Renamed".into();
    leaf.interface
        .inputs
        .insert(0, port("New", PortShape::Scalar));
    put(&mut session, [leaf.clone()]);
    assert_eq!(session.project().trees()[&owner.id].links, owner.links);

    leaf.interface.inputs[1].shape = PortShape::Integer;
    assert!(matches!(
        session.transact(2, [Edit::PutTree(leaf)]),
        Err(Error::InvalidGraph(_))
    ));
    assert_eq!(session.revision(), 2);
}

#[test]
fn catalog_imports_dependencies_reuses_matches_and_resolves_collisions_atomically() {
    let (mut leaf, middle, root) = fixture();
    let mut source = ProjectSession::new(Project::new("Source"));
    put(&mut source, [leaf.clone(), middle.clone(), root.clone()]);
    let mut user = UserLibrary::default();
    user.add(
        Catalog::Project(source.project()),
        root.id,
        CollisionPolicy::Reject,
    )
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("user.mengerlib");
    user.save(&path).unwrap();
    let user = UserLibrary::open(path).unwrap();
    assert_eq!(user.trees().len(), 3);
    assert!(user.roots().contains(&root.id));

    let mut target = ProjectSession::new(Project::new("Target"));
    let import = || Edit::ImportTree {
        source: Catalog::User(&user),
        root: root.id,
        collision: CollisionPolicy::Reject,
    };
    assert_eq!(
        target.transact(0, [import()]).unwrap().tree_results,
        [root.id]
    );
    assert_eq!(target.transact(1, [import()]).unwrap().revision, 1);
    leaf.name = "Different definition".into();
    put(&mut target, [leaf.clone()]);
    assert!(
        matches!(target.transact(2, [import()]), Err(Error::TreeCollision(id)) if id == leaf.id)
    );
    assert_eq!(target.project().trees().len(), 3);
    let copy = target
        .transact(
            2,
            [Edit::ImportTree {
                source: Catalog::User(&user),
                root: root.id,
                collision: CollisionPolicy::Copy,
            }],
        )
        .unwrap()
        .tree_results[0];
    let trees = target.project().trees();
    let NodeKind::Group { tree: middle_copy } = trees[&copy].nodes[0].kind else {
        panic!("expected group")
    };
    let NodeKind::Group { tree: leaf_copy } = trees[&middle_copy].nodes[0].kind else {
        panic!("expected group")
    };
    assert_eq!(trees[&leaf_copy].metadata.derived_from, Some(leaf.id));
    assert_eq!(trees[&leaf.id].name, "Different definition");
    assert_eq!(trees[&leaf_copy].name, "Leaf");

    let path = directory.path().join("target.menger");
    target.project().save(&path).unwrap();
    drop(user);
    assert_eq!(Project::open(path).unwrap(), *target.project());
}

#[test]
fn bundled_library_can_be_used_and_derived_but_rejects_mutation() {
    let core = CoreLibrary::bundled();
    let core_tree = core.trees().values().next().unwrap();
    assert!(validate_trees(core.trees()).is_empty());
    assert_eq!(core.trees(), CoreLibrary::bundled().trees());
    let mut session = ProjectSession::new(Project::new("Use core"));
    let mut owner = NodeTree::new("Owner");
    owner.nodes.push(group(core_tree.id));
    let node = owner.nodes[0].id;
    let owner_id = owner.id;
    session
        .transact(
            0,
            [
                Edit::ImportTree {
                    source: Catalog::Core(&core),
                    root: core_tree.id,
                    collision: CollisionPolicy::Reject,
                },
                Edit::PutTree(owner),
            ],
        )
        .unwrap();
    assert!(matches!(
        session.transact(1, [Edit::RemoveTree(core_tree.id)]),
        Err(Error::ReadOnlyTree(_))
    ));
    let mut user = UserLibrary::default();
    user.add(
        Catalog::Project(session.project()),
        owner_id,
        CollisionPolicy::Reject,
    )
    .unwrap();
    assert!(matches!(
        user.replace((**core_tree).clone()),
        Err(Error::ReadOnlyTree(_))
    ));
    let derived = session
        .transact(
            1,
            [Edit::MakeSingleUser {
                owner: owner_id,
                node,
            }],
        )
        .unwrap()
        .tree_results[0];
    let mut editable = (*session.project().trees()[&derived]).clone();
    editable.name = "My operation".into();
    put(&mut session, [editable]);
    assert_eq!(session.project().trees()[&core_tree.id].name, "Add");
}

fn preset_text(values: usize) -> String {
    vec!["0"; values].join("\n")
}

#[test]
fn legacy_imports_preview_hdri_and_old_presets_without_changing_source() {
    let directory = tempfile::tempdir().unwrap();
    let preset = directory.path().join("slot_1.txt");
    let hdri = directory.path().join("test.hdr");
    let file = fs::File::create(&hdri).unwrap();
    image::codecs::hdr::HdrEncoder::new(file)
        .encode(&[image::Rgb([1.0, 0.5, 0.25])], 1, 1)
        .unwrap();
    image::RgbaImage::new(2, 2)
        .save(preset.with_extension("png"))
        .unwrap();
    fs::write(preset.with_extension("name"), "  Warm scene  ").unwrap();
    let contents = format!("HDRI={}\n{}", hdri.display(), preset_text(36));
    fs::write(&preset, &contents).unwrap();
    let prepared = LegacyImport::read(&preset).unwrap();
    assert!(prepared.warnings.is_empty(), "{:?}", prepared.warnings);
    assert_eq!(prepared.preset.name, "Warm scene");
    assert_eq!(prepared.preset.legacy_values.len(), 35);
    assert!(prepared.preset.preview.is_some());
    assert!(matches!(
        prepared.preset.environment,
        Environment::Embedded { .. }
    ));

    let mut session = ProjectSession::new(Project::new("Presets"));
    session.transact(0, [prepared.into_edit()]).unwrap();
    assert_eq!(fs::read_to_string(&preset).unwrap(), contents);
    let target = directory.path().join("presets.menger");
    session.project().save(&target).unwrap();
    fs::remove_file(&hdri).unwrap();
    fs::remove_file(preset.with_extension("png")).unwrap();
    assert_eq!(Project::open(target).unwrap(), *session.project());
    assert_eq!(session.project().resources().len(), 2);

    let missing = LegacyImport::read(&preset).unwrap();
    assert!(matches!(
        &missing.warnings[..],
        [ImportWarning::MissingHdri { .. }]
    ));
    assert!(matches!(
        missing.preset.environment,
        Environment::Missing { .. }
    ));
    for size in [17, 43, 95, PRESET_VALUE_COUNT] {
        fs::write(&preset, preset_text(size)).unwrap();
        assert_eq!(
            LegacyImport::read(&preset)
                .unwrap()
                .preset
                .legacy_values
                .len(),
            size
        );
    }
}

#[test]
fn container_rejects_future_version_truncation_and_missing_assets() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("project.menger");
    let first = Project::new("First");
    let next = Project::new("Replacement");
    first.save(&path).unwrap();
    next.save(&path).unwrap();
    assert_eq!(Project::open(&path).unwrap(), next);

    let saved = fs::read(&path).unwrap();
    let mut future = saved.clone();
    future[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
    fs::write(&path, future).unwrap();
    assert!(matches!(
        Project::open(&path),
        Err(Error::UnsupportedVersion { .. })
    ));
    fs::write(&path, &saved[..saved.len() - 1]).unwrap();
    assert!(Project::open(&path).is_err());
    fs::write(&path, &saved).unwrap();

    let preset = ProjectPreset {
        id: Id::new_v4(),
        name: "Missing preview".into(),
        legacy_values: vec![0.0; 17],
        preview: Some(Id::new_v4()),
        environment: Environment::Uniform,
        render_tree: None,
        scene_options: None,
    };
    let mut invalid = ProjectSession::new(next.clone());
    assert!(
        invalid
            .transact(
                0,
                [Edit::AddPreset {
                    preset: preset.clone(),
                    resources: BTreeMap::new()
                }]
            )
            .is_err()
    );
    assert_eq!(invalid.revision(), 0);
    let mut invalid_project = next;
    invalid_project.presets.insert(preset.id, preset);
    assert!(invalid_project.save(&path).is_err());
    assert_eq!(fs::read(&path).unwrap(), saved);
}

fn look_preset(name: &str, hdri: Id, preview: Id) -> ProjectPreset {
    ProjectPreset {
        id: Id::new_v4(),
        name: name.into(),
        legacy_values: vec![0.0; 17],
        preview: Some(preview),
        environment: Environment::Embedded { resource: hdri },
        render_tree: None,
        scene_options: Some(serde_json::json!({ "look": name })),
    }
}

#[test]
fn presets_that_share_a_picture_store_it_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("shared.menger");
    let hdri: Arc<[u8]> = vec![7_u8; 100_000].into();
    let mut session = ProjectSession::new(Project::new("Shared"));
    for name in ["One", "Two", "Three"] {
        let (hdri_id, preview_id) = (Id::new_v4(), Id::new_v4());
        let resources = BTreeMap::from([
            (hdri_id, Resource { kind: ResourceKind::RadianceHdr, bytes: hdri.clone() }),
            (preview_id, Resource { kind: ResourceKind::PreviewPng, bytes: name.as_bytes().into() }),
        ]);
        let revision = session.revision();
        session
            .transact(revision, [Edit::AddPreset { preset: look_preset(name, hdri_id, preview_id), resources }])
            .unwrap();
    }
    let project = session.project();
    let count = |kind| project.resources().values().filter(|resource| resource.kind == kind).count();
    assert_eq!(count(ResourceKind::RadianceHdr), 1);
    assert_eq!(count(ResourceKind::PreviewPng), 3);
    let environments: Vec<_> = project.presets().values().map(|preset| preset.environment.clone()).collect();
    assert!(environments.windows(2).all(|pair| pair[0] == pair[1]));
    assert!(matches!(environments[0], Environment::Embedded { .. }));
    project.save(&path).unwrap();
    assert!(fs::metadata(&path).unwrap().len() < 150_000);
    assert_eq!(Project::open(&path).unwrap(), *project);

    // Removing all but one preset keeps the shared picture; removing the last one drops it.
    let ids: Vec<_> = project.presets().keys().copied().collect();
    for id in &ids[..2] {
        let revision = session.revision();
        session.transact(revision, [Edit::RemovePreset(*id)]).unwrap();
    }
    assert_eq!(session.project().resources().len(), 2);
    let revision = session.revision();
    session.transact(revision, [Edit::RemovePreset(ids[2])]).unwrap();
    assert!(session.project().resources().is_empty());
}

#[test]
fn a_version_3_project_opens_and_is_saved_as_version_4() {
    let directory = tempfile::tempdir().unwrap();
    let (old, new) = (directory.path().join("old.menger"), directory.path().join("new.menger"));
    let hdri: Arc<[u8]> = vec![1_u8; 64].into();
    let (hdri_id, preview_id) = (Id::new_v4(), Id::new_v4());
    let mut preset = look_preset("Old", hdri_id, preview_id);
    // A version 3 file has neither new field.
    preset.scene_options = None;
    let resources = BTreeMap::from([
        (hdri_id, Resource { kind: ResourceKind::RadianceHdr, bytes: hdri }),
        (preview_id, Resource { kind: ResourceKind::PreviewPng, bytes: vec![2_u8; 8].into() }),
    ]);
    let mut session = ProjectSession::new(Project::new("Old project"));
    session.transact(0, [Edit::AddPreset { preset, resources }]).unwrap();
    session.project().save(&old).unwrap();
    let mut bytes = fs::read(&old).unwrap();
    assert_eq!(u32::from_le_bytes(bytes[8..12].try_into().unwrap()), 4);
    bytes[8..12].copy_from_slice(&3_u32.to_le_bytes());
    fs::write(&old, &bytes).unwrap();

    let opened = Project::open(&old).unwrap();
    assert_eq!(opened, *session.project());
    assert!(opened.presets().values().all(|preset| preset.render_tree.is_none() && preset.scene_options.is_none()));
    opened.save(&new).unwrap();
    let saved = fs::read(&new).unwrap();
    assert_eq!(u32::from_le_bytes(saved[8..12].try_into().unwrap()), 4);
    assert_eq!(Project::open(&new).unwrap(), opened);

    // The new fields survive a round trip and are checked on save.
    let mut with_look = opened.clone();
    let id = *with_look.presets.keys().next().unwrap();
    with_look.presets.get_mut(&id).unwrap().scene_options = Some(serde_json::json!({ "look": 1 }));
    with_look.save(&new).unwrap();
    assert_eq!(Project::open(&new).unwrap(), with_look);
    let mut bad_options = opened.clone();
    bad_options.presets.get_mut(&id).unwrap().scene_options = Some(serde_json::json!(3));
    assert!(bad_options.save(&new).is_err());
    let mut bad_tree = opened;
    bad_tree.presets.get_mut(&id).unwrap().render_tree = Some(Id::new_v4());
    assert!(bad_tree.save(&new).is_err());
}

#[test]
fn a_preset_can_be_renamed_and_updated_without_losing_shared_pictures() {
    let hdri: Arc<[u8]> = vec![5_u8; 256].into();
    let add = |session: &mut ProjectSession, name: &str, preview: &[u8]| {
        let (hdri_id, preview_id) = (Id::new_v4(), Id::new_v4());
        let preset = look_preset(name, hdri_id, preview_id);
        let id = preset.id;
        let resources = BTreeMap::from([
            (hdri_id, Resource { kind: ResourceKind::RadianceHdr, bytes: hdri.clone() }),
            (preview_id, Resource { kind: ResourceKind::PreviewPng, bytes: preview.into() }),
        ]);
        let revision = session.revision();
        session.transact(revision, [Edit::AddPreset { preset, resources }]).unwrap();
        id
    };
    let mut session = ProjectSession::new(Project::new("Edits"));
    let first = add(&mut session, "First", b"first preview");
    let second = add(&mut session, "Second", b"second preview");

    let revision = session.revision();
    session.transact(revision, [Edit::RenamePreset(first, "Renamed".into())]).unwrap();
    assert_eq!(session.project().presets()[&first].name, "Renamed");
    let revision = session.revision();
    assert!(session.transact(revision, [Edit::RenamePreset(Id::new_v4(), "x".into())]).is_err());

    // Updating replaces the preset: the old preview goes, the HDRI shared with the other stays.
    let mut updated = session.project().presets()[&first].clone();
    updated.legacy_values = vec![0.0; 18];
    updated.scene_options = Some(serde_json::json!({ "look": "changed" }));
    let new_preview = Id::new_v4();
    updated.preview = Some(new_preview);
    let resources = BTreeMap::from([(new_preview, Resource {
        kind: ResourceKind::PreviewPng,
        bytes: b"new preview".as_slice().into(),
    })]);
    let revision = session.revision();
    session.transact(revision, [Edit::UpdatePreset { preset: updated.clone(), resources }]).unwrap();
    let project = session.project();
    assert_eq!(project.presets().len(), 2);
    assert_eq!(project.presets()[&first].legacy_values.len(), 18);
    assert_eq!(project.presets()[&first].environment, project.presets()[&second].environment);
    let previews: Vec<_> = project.resources().values()
        .filter(|resource| resource.kind == ResourceKind::PreviewPng)
        .map(|resource| resource.bytes.to_vec())
        .collect();
    assert_eq!(previews.len(), 2);
    assert!(!previews.contains(&b"first preview".to_vec()));
    assert_eq!(project.resources().values().filter(|r| r.kind == ResourceKind::RadianceHdr).count(), 1);

    // An unknown preset cannot be updated, and a failed edit changes nothing.
    let mut unknown = updated;
    unknown.id = Id::new_v4();
    let revision = session.revision();
    assert!(session.transact(revision, [Edit::UpdatePreset { preset: unknown, resources: BTreeMap::new() }]).is_err());
    assert_eq!(session.project().presets().len(), 2);
}
