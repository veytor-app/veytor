//! Postal code geocoding and the distance between two points (resume matching spec §6.5,
//! ADR 0016 A8). Distance is shown, never scored.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::sync::LazyLock;

use crate::country_packs::{CountryCode, CountryPackRegistry, DistanceUnit};

#[cfg(test)]
mod tests;

/// The mean Earth radius of the Haversine distance.
pub const EARTH_RADIUS_KM: f64 = 6_371.008_8;

const KM_PER_MILE: f64 = 1.609_344;

/// A point in decimal degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LatLon {
    pub latitude: f64,
    pub longitude: f64,
}

/// The great-circle distance between two points on a sphere, in `unit`.
pub fn distance(a: LatLon, b: LatLon, unit: DistanceUnit) -> f64 {
    let (lat_a, lat_b) = (a.latitude.to_radians(), b.latitude.to_radians());
    let half_chord = ((lat_b - lat_a) / 2.0).sin().powi(2)
        + lat_a.cos()
            * lat_b.cos()
            * ((b.longitude - a.longitude).to_radians() / 2.0)
                .sin()
                .powi(2);
    // Rounding can push the value of antipodal points past 1.
    let km = 2.0 * EARTH_RADIUS_KM * half_chord.clamp(0.0, 1.0).sqrt().asin();
    from_km(km, unit)
}

/// `km` kilometres in `unit`.
pub fn from_km(km: f64, unit: DistanceUnit) -> f64 {
    match unit {
        DistanceUnit::Km => km,
        DistanceUnit::Mi => km / KM_PER_MILE,
    }
}

/// Finds where a postal code is.
pub trait PostalGeocoder: Send + Sync {
    /// The centroid of `postal_code` in `country`, or `None` for a code it does not know.
    fn locate(&self, country: CountryCode, postal_code: &str) -> Option<LatLon>;
}

/// The postal codes of a file in the GeoNames postal code format (tab separated: the country
/// code, the postal code, seven place columns, the latitude, and the longitude), held in memory
/// as lookup keys and coordinates only. An empty one knows no code, which is a deployment
/// without a configured file.
#[derive(Default)]
pub struct TsvPostalGeocoder {
    points: HashMap<(CountryCode, Box<str>), LatLon>,
}

impl TsvPostalGeocoder {
    /// Reads the file the operator configured. A file without one usable row is refused: it is
    /// the wrong file, such as the archive itself, and would leave every distance unknown.
    pub fn load(path: &Path) -> io::Result<Self> {
        let geocoder = Self::read(BufReader::new(File::open(path)?))?;
        if geocoder.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "no usable postal code row",
            ));
        }
        Ok(geocoder)
    }

    /// Reads the rows of `reader`. A row without a known country, a valid postal code, and
    /// coordinates is skipped. Of rows with the same normalized key, the first counts.
    pub fn read(mut reader: impl BufRead) -> io::Result<Self> {
        let mut geocoder = Self::default();
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? > 0 {
            geocoder.add(&String::from_utf8_lossy(&line));
            line.clear();
        }
        geocoder.points.shrink_to_fit();
        Ok(geocoder)
    }

    fn add(&mut self, line: &str) {
        let columns: Vec<&str> = line.trim_end_matches(['\r', '\n']).split('\t').collect();
        let degrees = |column: usize, limit: f64| {
            columns
                .get(column)
                .and_then(|value| value.trim().parse::<f64>().ok())
                .filter(|value| value.abs() <= limit)
        };
        let Some(country) = columns.first().and_then(|code| CountryCode::parse(code)) else {
            return;
        };
        let code = columns
            .get(1)
            .and_then(|code| CountryPackRegistry::normalize_postal_code(country, code));
        if let (Some(code), Some(latitude), Some(longitude)) =
            (code, degrees(9, 90.0), degrees(10, 180.0))
        {
            self.points
                .entry((country, code.into_boxed_str()))
                .or_insert(LatLon {
                    latitude,
                    longitude,
                });
        }
    }

    /// The number of postal codes known.
    pub fn len(&self) -> usize {
        self.points.len()
    }

    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }
}

impl PostalGeocoder for TsvPostalGeocoder {
    fn locate(&self, country: CountryCode, postal_code: &str) -> Option<LatLon> {
        let code = CountryPackRegistry::normalize_postal_code(country, postal_code)?;
        self.points.get(&(country, code.into_boxed_str())).copied()
    }
}

/// The committed test table: US Census ZCTA centroids and invented codes elsewhere.
pub struct FixturePostalGeocoder;

static FIXTURE: LazyLock<TsvPostalGeocoder> = LazyLock::new(|| {
    TsvPostalGeocoder::read(include_bytes!("geo/fixture_postal_codes.tsv").as_slice())
        .unwrap_or_default()
});

impl PostalGeocoder for FixturePostalGeocoder {
    fn locate(&self, country: CountryCode, postal_code: &str) -> Option<LatLon> {
        FIXTURE.locate(country, postal_code)
    }
}
