use super::*;
use proptest::prelude::*;

fn country(code: &str) -> CountryCode {
    CountryCode::parse(code).unwrap()
}

#[test]
fn a_known_distance_is_right_in_both_units() {
    let san_francisco = FixturePostalGeocoder
        .locate(country("US"), "94103")
        .unwrap();
    let new_york = FixturePostalGeocoder
        .locate(country("US"), "10001")
        .unwrap();

    let km = distance(san_francisco, new_york, DistanceUnit::Km);
    let mi = distance(san_francisco, new_york, DistanceUnit::Mi);

    assert!((4100.0..4150.0).contains(&km), "{km}");
    assert!((mi - km / 1.609_344).abs() < 1e-9);
}

#[test]
fn a_file_is_read_with_the_pack_normalization_and_the_first_row_of_a_key() {
    let rows = "US\t94103-1234\ta\t\t\t\t\t\t\t1.0\t2.0\t4\r\n\
                US\t94103\tb\t\t\t\t\t\t\t3.0\t4.0\t4\n\
                BR\t01310100\tc\t\t\t\t\t\t\t5.0\t6.0\t\n\
                US\t10001\tbad latitude\t\t\t\t\t\t\t91\t0\t\n\
                US\t10002\tshort row\n\
                XX\t10003\tunknown country\t\t\t\t\t\t\t1\t1\t\n";

    let geocoder = TsvPostalGeocoder::read(rows.as_bytes()).unwrap();

    assert_eq!(geocoder.len(), 2);
    let first = LatLon {
        latitude: 1.0,
        longitude: 2.0,
    };
    assert_eq!(geocoder.locate(country("US"), "94103"), Some(first));
    assert!(geocoder.locate(country("BR"), "01310-100").is_some());
    assert_eq!(geocoder.locate(country("US"), "10001"), None);
    assert_eq!(geocoder.locate(country("DE"), "94103"), None);
}

#[test]
fn without_a_file_no_code_is_known() {
    assert_eq!(
        TsvPostalGeocoder::default().locate(country("US"), "94103"),
        None
    );
}

fn point() -> impl Strategy<Value = LatLon> {
    (-90.0..=90.0, -180.0..=180.0).prop_map(|(latitude, longitude)| LatLon {
        latitude,
        longitude,
    })
}

proptest! {
    #[test]
    fn the_haversine_distance_is_a_metric(a in point(), b in point(), c in point()) {
        let d = |x, y| distance(x, y, DistanceUnit::Km);

        prop_assert_eq!(d(a, a), 0.0);
        prop_assert!((d(a, b) - d(b, a)).abs() < 1e-9);
        prop_assert!(d(a, b) >= 0.0);
        prop_assert!(d(a, b) <= std::f64::consts::PI * EARTH_RADIUS_KM + 1e-9);
        prop_assert!(d(a, c) <= d(a, b) + d(b, c) + 1e-9);
        prop_assert!((distance(a, b, DistanceUnit::Mi) * 1.609_344 - d(a, b)).abs() < 1e-9);
    }
}
