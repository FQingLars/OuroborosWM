use super::*;

impl Workspace {
    pub fn refresh_styles(&mut self) -> Result<(), Box<dyn Error>> {
        self.styles
            .compute(&self.tree, self.shell.inspector_mut())?;
        if let Some(style) = self.styles.effective(self.panel) {
            self.panel_style = style.clone();
        }
        Ok(())
    }

    /// Registers the SPIR-V materials declared by the Lua UI once per renderer.
    /// A broken material is isolated to the object/type that uses it.
    pub fn ensure_materials(
        &mut self,
        renderer: &mut SceneRenderer<'_>,
    ) -> Result<(), Box<dyn Error>> {
        for material in self.behavior.materials().to_vec() {
            if self.material_ids.contains_key(&material.name) {
                continue;
            }
            self.material_params
                .insert(material.name.clone(), material.parameters.clone());
            match renderer.register_material(
                &material.vertex_spv,
                &material.fragment_spv,
                &material.vertex_entry,
                &material.fragment_entry,
            ) {
                Ok(id) => {
                    self.material_ids.insert(material.name, Some(id));
                }
                Err(error) => {
                    eprintln!("cannot register material '{}': {error}", material.name);
                    self.material_ids.insert(material.name, None);
                }
            }
        }
        Ok(())
    }

    /// Uploads the PNG images declared by `wm.image` once per renderer.
    ///
    /// The renderer owns the textures; the workspace only keeps the name ->
    /// [`TextureId`] mapping used by `background_image`, `icon`/`source` and
    /// `config.desktop.wallpaper`. A failed upload is remembered as `None`, so
    /// the object falls back without retrying every frame.
    pub fn ensure_images(
        &mut self,
        renderer: &mut SceneRenderer<'_>,
    ) -> Result<(), Box<dyn Error>> {
        for image in &self.images {
            if self.image_ids.contains_key(&image.name) {
                continue;
            }
            let texture = renderer.textures_mut().upload(
                image.width,
                image.height,
                ash::vk::Format::R8G8B8A8_UNORM,
                &image.pixels,
            );
            match texture {
                Ok(texture) => {
                    self.image_ids.insert(image.name.clone(), Some(texture));
                }
                Err(error) => {
                    eprintln!("cannot upload image '{}': {error}", image.name);
                    self.image_ids.insert(image.name.clone(), None);
                }
            }
        }
        Ok(())
    }

    /// Drops image handles after the renderer was recreated.
    ///
    /// [`TextureId`]s are owned by one `SceneRenderer`, so the next
    /// [`Workspace::ensure_images`] re-uploads every declared image. Client
    /// frames are cleared separately by the presenter.
    pub fn reset_images(&mut self) {
        self.image_ids.clear();
        self.warned.borrow_mut().clear();
    }

    /// Drops `MaterialId` handles owned by the previous renderer.
    ///
    /// `TextureId` and `MaterialId` are renderer-local, so a renderer rebuilt
    /// after hotplug or VT resume must not keep the old ids. The next
    /// [`Workspace::ensure_materials`] re-registers every declared material.
    pub fn reset_materials(&mut self) {
        self.material_ids.clear();
        self.material_params.clear();
    }

    /// GPU texture of a declared image, if it uploaded successfully.
    #[must_use]
    pub fn image_texture(&self, name: &str) -> Option<TextureId> {
        self.image_ids.get(name).copied().flatten()
    }

    /// Whether an image name is declared by `wm.image`.
    #[must_use]
    pub fn has_image(&self, name: &str) -> bool {
        self.images.iter().any(|image| image.name == name)
    }

    /// Whether a Lua object (or ancestor) owns pointer press/release/click.
    #[must_use]
    pub fn wants_pointer(&self, object: ObjectId) -> bool {
        self.behavior.wants_pointer(&self.tree, object)
    }
}
