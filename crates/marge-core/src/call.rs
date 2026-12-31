//! What a service call asks an entity to do, once its data has passed the
//! service's checks.

use crate::light::Params;

/// One validated service call, as the entity it reaches sees it.
#[derive(Clone, Debug, PartialEq)]
pub enum Call {
    /// `turn_on`, with a light's arguments; a switch's or climate's are empty.
    TurnOn(Params),
    /// `turn_off`, with a light's arguments; a switch's, fan's, or climate's are empty.
    TurnOff(Params),
    /// `toggle`: a light's arguments are those of `turn_on`.
    Toggle(Params),
    /// `number.set_value`: a finite float.
    SetValue(f64),
    /// `select.select_option`: the option, as text.
    SelectOption(String),
    SelectFirst,
    SelectLast,
    /// `select.select_next`: past the last option, back to the first.
    SelectNext { cycle: bool },
    /// `select.select_previous`: before the first option, on to the last.
    SelectPrevious { cycle: bool },
    /// `button.press`.
    Press,
    /// `fan.turn_on`: optional speed percentage (0..=100) and preset mode.
    FanTurnOn { percentage: Option<u8>, preset_mode: Option<String> },
    /// `fan.set_percentage`: 0..=100.
    FanSetPercentage(u8),
    /// `fan.increase_speed`: optional step (0..=100).
    FanIncreaseSpeed(Option<u8>),
    /// `fan.decrease_speed`: optional step (0..=100).
    FanDecreaseSpeed(Option<u8>),
    /// `fan.oscillate`.
    FanOscillate(bool),
    /// `fan.set_direction`.
    FanSetDirection(String),
    /// `fan.set_preset_mode`.
    FanSetPresetMode(String),
    /// `cover.open_cover`.
    OpenCover,
    /// `cover.close_cover`.
    CloseCover,
    /// `cover.stop_cover`.
    StopCover,
    /// `cover.set_cover_position`: 0..=100.
    SetCoverPosition(u8),
    /// `cover.open_cover_tilt`.
    OpenCoverTilt,
    /// `cover.close_cover_tilt`.
    CloseCoverTilt,
    /// `cover.stop_cover_tilt`.
    StopCoverTilt,
    /// `cover.set_cover_tilt_position`: 0..=100.
    SetCoverTiltPosition(u8),
    /// `cover.toggle_cover_tilt`.
    ToggleCoverTilt,
    /// `climate.set_hvac_mode`.
    SetHvacMode(String),
    /// `climate.set_temperature`.
    SetTemperature {
        temperature: Option<f64>,
        target_temp_low: Option<f64>,
        target_temp_high: Option<f64>,
        hvac_mode: Option<String>,
    },
    /// `climate.set_humidity`.
    SetHumidity(i64),
    /// `climate.set_fan_mode`.
    SetFanMode(String),
    /// `climate.set_swing_mode`.
    SetSwingMode(String),
    /// `climate.set_swing_horizontal_mode`.
    SetSwingHorizontalMode(String),
    /// `climate.set_preset_mode`.
    SetPresetMode(String),
    /// `mqtt.publish`, which is to no entity.
    Publish { topic: String, payload: String, qos: u8, retain: bool },
}

impl Call {
    /// The service's name in its domain.
    pub fn service(&self) -> &'static str {
        match self {
            Call::TurnOn(_) | Call::FanTurnOn { .. } => "turn_on",
            Call::TurnOff(_) => "turn_off",
            Call::Toggle(_) => "toggle",
            Call::SetValue(_) => "set_value",
            Call::SelectOption(_) => "select_option",
            Call::SelectFirst => "select_first",
            Call::SelectLast => "select_last",
            Call::SelectNext { .. } => "select_next",
            Call::SelectPrevious { .. } => "select_previous",
            Call::Press => "press",
            Call::FanSetPercentage(_) => "set_percentage",
            Call::FanIncreaseSpeed(_) => "increase_speed",
            Call::FanDecreaseSpeed(_) => "decrease_speed",
            Call::FanOscillate(_) => "oscillate",
            Call::FanSetDirection(_) => "set_direction",
            Call::FanSetPresetMode(_) => "set_preset_mode",
            Call::OpenCover => "open_cover",
            Call::CloseCover => "close_cover",
            Call::StopCover => "stop_cover",
            Call::SetCoverPosition(_) => "set_cover_position",
            Call::OpenCoverTilt => "open_cover_tilt",
            Call::CloseCoverTilt => "close_cover_tilt",
            Call::StopCoverTilt => "stop_cover_tilt",
            Call::SetCoverTiltPosition(_) => "set_cover_tilt_position",
            Call::ToggleCoverTilt => "toggle_cover_tilt",
            Call::SetHvacMode(_) => "set_hvac_mode",
            Call::SetTemperature { .. } => "set_temperature",
            Call::SetHumidity(_) => "set_humidity",
            Call::SetFanMode(_) => "set_fan_mode",
            Call::SetSwingMode(_) => "set_swing_mode",
            Call::SetSwingHorizontalMode(_) => "set_swing_horizontal_mode",
            Call::SetPresetMode(_) => "set_preset_mode",
            Call::Publish { .. } => "publish",
        }
    }
}

#[cfg(test)]
impl Call {
    /// `turn_on`, `turn_off` or `toggle` by name, for tests that pick one.
    pub(crate) fn named(service: &str, params: Params) -> Call {
        match service {
            "turn_on" => Call::TurnOn(params),
            "turn_off" => Call::TurnOff(params),
            "toggle" => Call::Toggle(params),
            other => panic!("{other} is not turn_on, turn_off or toggle"),
        }
    }
}
