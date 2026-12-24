use super::*;

fn wire(temp: f32, humidity: f32) -> Vec<u8> {
    [temp.to_be_bytes(), humidity.to_be_bytes()].concat()
}

#[test]
fn climate_reading_is_in_metric_order() {
    assert_eq!(
        decode_climate(&wire(21.5, 48.0)),
        Decoded::Reading(vec![21.5, 48.0])
    );
}

#[test]
fn both_values_minus_one_is_a_sensor_fault() {
    assert_eq!(decode_climate(&wire(-1.0, -1.0)), Decoded::Fault);
}

#[test]
fn minus_one_degree_with_real_humidity_is_a_reading() {
    assert_eq!(
        decode_climate(&wire(-1.0, 60.0)),
        Decoded::Reading(vec![-1.0, 60.0])
    );
}

#[test]
fn non_finite_value_is_a_sensor_fault() {
    assert_eq!(decode_climate(&wire(f32::NAN, 60.0)), Decoded::Fault);
    assert_eq!(decode_climate(&wire(20.0, f32::INFINITY)), Decoded::Fault);
}

#[test]
fn wrong_length_is_malformed() {
    assert_eq!(decode_climate(&[0; 7]), Decoded::Malformed);
}

#[test]
fn metric_keys_are_unique() {
    let mut keys: Vec<_> = metrics().map(|metric| metric.key).collect();
    keys.sort_unstable();
    let count = keys.len();
    keys.dedup();
    assert_eq!(keys.len(), count);
}
