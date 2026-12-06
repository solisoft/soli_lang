//! Clock and timing built-in functions.
//!
//! Provides sleep() function. Use DateTime.microtime() for current timestamp.

use soli_core::interpreter::environment::Environment;
use soli_core::interpreter::value::{NativeFunction, Value};

/// Register all clock built-in functions.
pub fn register_clock_builtins(env: &mut Environment) {
    // sleep(seconds) - Pause execution for given seconds
    env.define(
        "sleep".to_string(),
        Value::NativeFunction(NativeFunction::new("sleep", Some(1), |args| {
            match &args[0] {
                Value::Int(n) => {
                    if let Ok(seconds) = u64::try_from(*n) {
                        soli_platform::coop::sleep(std::time::Duration::from_secs(seconds));
                    }
                    Ok(Value::Null)
                }
                Value::Float(f) if *f < 0.0 => Ok(Value::Null),
                Value::Float(f) => {
                    let pause = std::time::Duration::try_from_secs_f64(*f)
                        .map_err(|_| format!("sleep() cannot wait {f} seconds"))?;
                    soli_platform::coop::sleep(pause);
                    Ok(Value::Null)
                }
                _ => Err("sleep() expects number".to_string()),
            }
        })),
    );

    // microtime() has been moved to DateTime.microtime()
}
