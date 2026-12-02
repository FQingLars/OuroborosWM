use super::*;

#[derive(Clone, Debug)]
pub struct DesktopConfig {
    pub name: String,
    pub width: f32,
    pub height: f32,
    pub panel_height: f32,
    pub background: String,
    pub panel_background: String,
    pub panel_foreground: String,
    pub focus_border: String,
    pub focus_width: f32,
    /// Physical pixels per logical workspace unit.
    pub scale: f64,
    /// Optional per-connector scale overrides keyed by output name.
    pub output_scales: BTreeMap<String, f64>,
    /// Optional `wm.image` name drawn below every object as the wallpaper.
    pub wallpaper: Option<String>,
}

impl DesktopConfig {
    pub fn from_runtime(runtime: &ConfigRuntime) -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            name: string(runtime, "config.name")?,
            width: number(runtime, "config.desktop.width")?,
            height: number(runtime, "config.desktop.height")?,
            panel_height: number(runtime, "config.panel.height")?,
            background: string(runtime, "config.desktop.background")?,
            panel_background: string(runtime, "config.panel.background")?,
            panel_foreground: string(runtime, "config.panel.foreground")?,
            focus_border: optional_string(runtime, "config.focus.border")
                .unwrap_or_else(|| "#89b4fa".to_owned()),
            focus_width: optional_number(runtime, "config.focus.width").unwrap_or(2.0),
            scale: {
                let scale = optional_number(runtime, "config.desktop.scale").unwrap_or(1.0);
                if !scale.is_finite() || scale <= 0.0 {
                    return Err("config.desktop.scale must be finite and positive".into());
                }
                f64::from(scale)
            },
            output_scales: parse_output_scales(runtime)?,
            wallpaper: optional_string(runtime, "config.desktop.wallpaper"),
        })
    }

    pub fn theme(&self) -> Result<StyleEngine, Box<dyn Error>> {
        let mut engine = StyleEngine::new();
        engine.registry_mut().register(PropertyDefinition::new(
            "background",
            false,
            json!(self.background),
        ))?;
        engine.registry_mut().register(PropertyDefinition::new(
            "foreground",
            true,
            json!("#ffffff"),
        ))?;
        engine.registry_mut().register(PropertyDefinition::new(
            "thickness",
            false,
            json!(self.panel_height),
        ))?;

        let mut sheet = StyleSheet::new();
        sheet.push(Rule::new(
            Selector::parse("panel")?,
            vec![
                ("background".into(), json!(self.panel_background)),
                ("foreground".into(), json!(self.panel_foreground)),
                ("thickness".into(), json!(self.panel_height)),
            ],
        ));
        sheet.push(Rule::new(
            Selector::parse("window")?,
            vec![
                ("focus_border".into(), json!(self.focus_border)),
                ("focus_width".into(), json!(self.focus_width)),
            ],
        ));
        engine.set_sheet(Layer::Theme, sheet);
        Ok(engine)
    }
}

pub fn ppm_bytes(frame: &RenderedFrame) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(16 + frame.width() as usize * frame.height() as usize * 3);
    bytes.extend_from_slice(format!("P6\n{} {}\n255\n", frame.width(), frame.height()).as_bytes());
    for y in 0..frame.height() {
        for x in 0..frame.width() {
            let [red, green, blue, _] = frame
                .pixel_rgba(x, y)
                .expect("readback dimensions match the frame");
            bytes.extend_from_slice(&[red, green, blue]);
        }
    }
    bytes
}

pub(crate) fn content_insets(value: &serde_json::Value) -> (f32, f32, f32, f32) {
    let number = |value: Option<&serde_json::Value>| {
        value
            .and_then(serde_json::Value::as_f64)
            .filter(|value| value.is_finite())
            .map_or(0.0, |value| value as f32)
    };
    if let Some(values) = value.as_array()
        && values.len() >= 4
    {
        return (
            number(values.first()),
            number(values.get(1)),
            number(values.get(2)),
            number(values.get(3)),
        );
    }
    if let Some(values) = value.as_object() {
        return (
            number(values.get("top")),
            number(values.get("right")),
            number(values.get("bottom")),
            number(values.get("left")),
        );
    }
    (0.0, 0.0, 0.0, 0.0)
}

pub fn string(runtime: &ConfigRuntime, expression: &str) -> Result<String, Box<dyn Error>> {
    runtime
        .eval(expression)?
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{expression} must be a string").into())
}

pub fn number(runtime: &ConfigRuntime, expression: &str) -> Result<f32, Box<dyn Error>> {
    let value = runtime.eval(expression)?;
    value
        .as_f64()
        .map(|number| number as f32)
        .ok_or_else(|| format!("{expression} must be a number").into())
}

pub(crate) fn optional_string(runtime: &ConfigRuntime, expression: &str) -> Option<String> {
    runtime
        .eval(expression)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
}

pub(crate) fn optional_number(runtime: &ConfigRuntime, expression: &str) -> Option<f32> {
    runtime
        .eval(expression)
        .ok()
        .and_then(|value| value.as_f64())
        .map(|number| number as f32)
}

pub(crate) fn parse_output_scales(
    runtime: &ConfigRuntime,
) -> Result<BTreeMap<String, f64>, Box<dyn Error>> {
    let Ok(value) = runtime.eval("config.outputs") else {
        return Ok(BTreeMap::new());
    };
    if value.is_null() {
        return Ok(BTreeMap::new());
    }
    let Some(outputs) = value.as_object() else {
        return Err("config.outputs must be a table keyed by output name".into());
    };
    let mut scales = BTreeMap::new();
    for (name, entry) in outputs {
        let Some(entry) = entry.as_object() else {
            return Err(format!("config.outputs.{name} must be a table").into());
        };
        let Some(value) = entry.get("scale") else {
            continue;
        };
        let Some(scale) = value.as_f64() else {
            return Err(format!("config.outputs.{name}.scale must be a number").into());
        };
        if !scale.is_finite() || scale <= 0.0 {
            return Err(format!("config.outputs.{name}.scale must be finite and positive").into());
        }
        scales.insert(name.clone(), scale);
    }
    Ok(scales)
}

pub(crate) fn dimension(value: f32, name: &str) -> Result<u32, Box<dyn Error>> {
    if !value.is_finite() || value <= 0.0 || value > u32::MAX as f32 {
        return Err(format!("{name} must be a positive finite dimension").into());
    }
    Ok(value.round() as u32)
}
