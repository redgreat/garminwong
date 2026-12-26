//! GarminDevice.xml 的最小解析器。
//!
//! 只提取设备身份和 `MassStorageMode/DataType` 下的 FIT 目录声明，不引入完整 XML 依赖，
//! 避免为了一个固定结构的设备描述文件拉一堆 crate。

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DataTypePath {
    pub name: String,
    pub path: String,
    pub base_name: Option<String>,
    pub extension: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GarminDevice {
    pub id: String,
    pub model: String,
    pub firmware: String,
    pub data_types: Vec<DataTypePath>,
}

fn tag_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let rest = &xml[start..];
    let end = rest.find(&close)?;
    Some(rest[..end].trim().to_string())
}

fn blocks<'a>(xml: &'a str, open: &str, close: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find(open) {
        let after = &rest[start + open.len()..];
        let Some(end) = after.find(close) else {
            break;
        };
        out.push(&after[..end]);
        rest = &after[end + close.len()..];
    }
    out
}

pub fn parse(xml: &str) -> Result<GarminDevice, String> {
    let model_block = blocks(xml, "<Model>", "</Model>")
        .into_iter()
        .next()
        .ok_or_else(|| "GarminDevice.xml 缺少 <Model>".to_string())?;
    let model = tag_text(model_block, "Description")
        .ok_or_else(|| "GarminDevice.xml 缺少 <Description>".to_string())?;
    let firmware = tag_text(model_block, "SoftwareVersion").unwrap_or_default();
    let id = tag_text(xml, "Id").ok_or_else(|| "GarminDevice.xml 缺少 <Id>".to_string())?;

    let mut data_types = Vec::new();
    let mass = blocks(xml, "<MassStorageMode>", "</MassStorageMode>")
        .into_iter()
        .next()
        .unwrap_or(xml);
    for dt in blocks(mass, "<DataType>", "</DataType>") {
        let name = tag_text(dt, "Name").unwrap_or_default();
        for file in blocks(dt, "<File>", "</File>") {
            let direction = tag_text(file, "TransferDirection").unwrap_or_default();
            if direction != "OutputFromUnit" && direction != "InputOutput" {
                continue;
            }
            let Some(path) = tag_text(file, "Path") else {
                continue;
            };
            let extension = tag_text(file, "FileExtension").unwrap_or_else(|| "FIT".to_string());
            let base_name = tag_text(file, "BaseName");
            data_types.push(DataTypePath {
                name: name.clone(),
                path: path.replace('\\', "/"),
                base_name,
                extension,
            });
        }
    }

    Ok(GarminDevice {
        id,
        model,
        firmware,
        data_types,
    })
}

/// 只保留 FIT 文件类型（FIT_TYPE_x / FITBinary），并返回 (fit_type 名, 相对路径)。
pub fn fit_paths(device: &GarminDevice) -> Vec<(String, String)> {
    device
        .data_types
        .iter()
        .filter(|d| {
            d.extension.eq_ignore_ascii_case("FIT")
                && (d.name.starts_with("FIT_TYPE_") || d.name == "FITBinary")
        })
        .map(|d| (d.name.clone(), d.path.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"<?xml version="1.0"?><Device xmlns="x"><Model><PartNumber>006-B4368-00</PartNumber><SoftwareVersion>404</SoftwareVersion><Description>eTrex Solar</Description></Model><Id>3462757015</Id><MassStorageMode><DataType><Name>FIT_TYPE_4</Name><File><Specification><Identifier>FIT</Identifier></Specification><Location><Path>Garmin/Activities</Path><FileExtension>FIT</FileExtension></Location><TransferDirection>OutputFromUnit</TransferDirection></File></DataType><DataType><Name>FIT_TYPE_2</Name><File><Location><Path>Garmin/Settings</Path><FileExtension>FIT</FileExtension></Location><TransferDirection>OutputFromUnit</TransferDirection></File><File><Location><Path>Garmin/NewFiles</Path><FileExtension>FIT</FileExtension></Location><TransferDirection>InputToUnit</TransferDirection></File></DataType><DataType><Name>GPXData</Name><File><Location><Path>Garmin/NewFiles</Path><FileExtension>GPX</FileExtension></Location><TransferDirection>InputToUnit</TransferDirection></File></DataType></MassStorageMode></Device>"#;

    #[test]
    fn parses_identity_and_fit_paths() {
        let d = parse(SAMPLE).unwrap();
        assert_eq!(d.id, "3462757015");
        assert_eq!(d.model, "eTrex Solar");
        assert_eq!(d.firmware, "404");
        let paths = fit_paths(&d);
        assert_eq!(
            paths,
            vec![
                ("FIT_TYPE_4".to_string(), "Garmin/Activities".to_string()),
                ("FIT_TYPE_2".to_string(), "Garmin/Settings".to_string()),
            ]
        );
    }
}
