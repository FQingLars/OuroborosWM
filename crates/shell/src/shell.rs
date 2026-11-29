use ouroboroswm_core::{ObjectId, ObjectTree, Rect};
use ouroboroswm_inspect::{Inspector, TypeId};

use crate::{ShellError, ShellTypes};

/// Collection of built-in shell types plus their inspector bindings.
///
/// A `Shell` does not own the tree: callers pass the same tree they use for
/// client windows, which keeps one object graph for the whole desktop.
#[derive(Debug)]
pub struct Shell {
    inspector: Inspector,
    types: ShellTypes,
}

impl Shell {
    /// Registers all built-in shell types.
    pub fn new() -> Result<Self, ShellError> {
        let mut inspector = Inspector::new();
        let mut ids = Vec::with_capacity(9);
        for definition in ShellTypes::definitions() {
            ids.push(inspector.register_type(definition)?);
        }
        let [
            window,
            panel,
            button,
            icon,
            text,
            frame,
            inspector_type,
            popup_type,
            layer_type,
        ] = ids.as_slice()
        else {
            unreachable!("ShellTypes::definitions returns exactly nine types");
        };
        Ok(Self {
            inspector,
            types: ShellTypes {
                window: *window,
                panel: *panel,
                button: *button,
                icon: *icon,
                text: *text,
                frame: *frame,
                inspector: *inspector_type,
                popup: *popup_type,
                layer: *layer_type,
            },
        })
    }

    #[must_use]
    pub fn inspector(&self) -> &Inspector {
        &self.inspector
    }

    pub fn inspector_mut(&mut self) -> &mut Inspector {
        &mut self.inspector
    }

    #[must_use]
    pub fn types(&self) -> &ShellTypes {
        &self.types
    }

    /// Creates a node of a registered shell type and binds it to the inspector.
    ///
    /// If binding fails (for example a `TypeId` from another registry), the node
    /// is removed again so the tree is never left with an uninspectable object.
    pub fn spawn(
        &mut self,
        tree: &mut ObjectTree,
        type_id: TypeId,
        parent: Option<ObjectId>,
        rect: Rect,
    ) -> Result<ObjectId, ShellError> {
        let id = tree.create(parent, rect)?;
        if let Err(error) = self.inspector.bind(id, type_id) {
            tree.remove(id)?;
            return Err(error.into());
        }
        Ok(id)
    }

    pub fn spawn_window(
        &mut self,
        tree: &mut ObjectTree,
        parent: Option<ObjectId>,
        rect: Rect,
    ) -> Result<ObjectId, ShellError> {
        self.spawn(tree, self.types.window, parent, rect)
    }

    pub fn spawn_panel(
        &mut self,
        tree: &mut ObjectTree,
        parent: Option<ObjectId>,
        rect: Rect,
    ) -> Result<ObjectId, ShellError> {
        self.spawn(tree, self.types.panel, parent, rect)
    }

    pub fn spawn_button(
        &mut self,
        tree: &mut ObjectTree,
        parent: Option<ObjectId>,
        rect: Rect,
    ) -> Result<ObjectId, ShellError> {
        self.spawn(tree, self.types.button, parent, rect)
    }

    pub fn spawn_icon(
        &mut self,
        tree: &mut ObjectTree,
        parent: Option<ObjectId>,
        rect: Rect,
    ) -> Result<ObjectId, ShellError> {
        self.spawn(tree, self.types.icon, parent, rect)
    }

    pub fn spawn_text(
        &mut self,
        tree: &mut ObjectTree,
        parent: Option<ObjectId>,
        rect: Rect,
    ) -> Result<ObjectId, ShellError> {
        self.spawn(tree, self.types.text, parent, rect)
    }

    pub fn spawn_frame(
        &mut self,
        tree: &mut ObjectTree,
        parent: Option<ObjectId>,
        rect: Rect,
    ) -> Result<ObjectId, ShellError> {
        self.spawn(tree, self.types.frame, parent, rect)
    }

    pub fn spawn_inspector(
        &mut self,
        tree: &mut ObjectTree,
        parent: Option<ObjectId>,
        rect: Rect,
    ) -> Result<ObjectId, ShellError> {
        self.spawn(tree, self.types.inspector, parent, rect)
    }

    pub fn spawn_popup(
        &mut self,
        tree: &mut ObjectTree,
        parent: Option<ObjectId>,
        rect: Rect,
    ) -> Result<ObjectId, ShellError> {
        self.spawn(tree, self.types.popup, parent, rect)
    }

    pub fn spawn_layer(
        &mut self,
        tree: &mut ObjectTree,
        parent: Option<ObjectId>,
        rect: Rect,
    ) -> Result<ObjectId, ShellError> {
        self.spawn(tree, self.types.layer, parent, rect)
    }
}
