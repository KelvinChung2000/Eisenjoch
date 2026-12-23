//! The routed design as FASM++, with the names of the FASM section of the chip database.

use fasm::{Header, Line, Pin};
use fasm_device::{
    assemble, write_design, DesignError, Device, LoadError, NetDriver, PhysicalCell, PhysicalNet,
    PhysicalNetlist, SiteId,
};
use log::warn;
use thiserror::Error;

use super::fasm::{
    bel_name, cell_features, fasm_features, fasm_text, pip_name, FasmError, FasmNames,
};
use crate::chipdb::{PipId, PseudoPip, UnknownPipFlags};
use crate::context::Context;
use crate::netlist::{CellInfo, CellPin, NetInfo};

#[derive(Debug, Error)]
pub enum FasmppError {
    #[error(transparent)]
    Fasm(#[from] FasmError),
    #[error(transparent)]
    Device(#[from] LoadError),
    #[error("The chip database serves the parts {}. Name one of them as the part of the design.", parts.join(", "))]
    UnnamedPart { parts: Vec<String> },
    #[error(
        "Cell {cell} is a region plug, which FASM++ output does not support. Write FASM instead."
    )]
    RegionPlug { cell: String },
    #[error("Pip {pip} of net {net} is in a pseudo-pip chain, which FASM++ output does not support. Write FASM instead.")]
    PseudoPipChain { pip: String, net: String },
    #[error("BEL {bel} of cell {cell} is not one site of the FASM section. Write FASM instead.")]
    BelWithoutSite { bel: String, cell: String },
    #[error(
        "Feature {feature} of cell {cell} belongs to another site than {site}. Write FASM instead."
    )]
    FeatureOfOtherSite {
        feature: String,
        cell: String,
        site: String,
    },
    #[error("Net {net} has a route and no driver. Give the net a driver, or remove its route.")]
    UndrivenNet { net: String },
    #[error("The routed design breaks a rule of FASM++. Correct the design:\n{0}")]
    Design(#[from] DesignError),
}

impl From<UnknownPipFlags> for FasmppError {
    fn from(error: UnknownPipFlags) -> Self {
        Self::Fasm(error.into())
    }
}

/// The routed design as FASM++: each placed cell on its site and a path for each routed net.
/// `part` names one of the parts of the chip database. `None` stands for the only part.
///
/// Fails where [`fasm_features`] fails, and for a design that `fasm-toolkit compile` refuses.
pub fn fasmpp_text(ctx: &Context, part: Option<&str>) -> Result<String, FasmppError> {
    fasm_features(ctx)?;
    no_pseudo_pips(ctx)?;
    let names = FasmNames::of(ctx)?;
    let device = Device::from_bytes(ctx.chipdb().bytes())?;
    let part = match (part, device.parts()) {
        (Some(part), _) => part,
        (None, [part]) => part,
        (None, parts) => {
            return Err(FasmppError::UnnamedPart {
                parts: parts.to_vec(),
            })
        }
    };
    let writer = Writer {
        ctx,
        names: &names,
        device: &device,
    };
    let written = write_design(&assemble(writer.netlist(part)?, &device)?, &device)?;
    for renamed in written.renamed {
        warn!(
            "FASM++ cannot define the name {}, so its text has {}",
            renamed.name, renamed.new_name
        );
    }
    Ok(written.text)
}

struct Writer<'a> {
    ctx: &'a Context,
    names: &'a FasmNames<'a>,
    device: &'a Device,
}

impl Writer<'_> {
    fn netlist(&self, part: &str) -> Result<PhysicalNetlist, FasmppError> {
        let design = &self.ctx.design;
        let mut cells = (design.iter_alive_cells())
            .map(|(_, cell)| self.cell(cell))
            .collect::<Result<Vec<_>, _>>()?;
        cells.sort_by(|a, b| a.name.cmp(&b.name));
        let mut nets = (design.iter_alive_nets())
            .filter(|(_, net)| !net.wires.is_empty() || (net.has_driver() && net.num_users() > 0))
            .map(|(_, net)| self.net(net))
            .collect::<Result<Vec<_>, _>>()?;
        nets.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(PhysicalNetlist {
            header: Header {
                name: self.ctx.name_of(design.top_module).to_owned(),
                part: part.to_owned(),
                span: None,
            },
            cells,
            nets,
            lines: Vec::new(),
        })
    }

    /// The site of the BEL of `cell`.
    fn site(&self, cell: &CellInfo) -> Result<SiteId, FasmppError> {
        let name = self.ctx.name_of(cell.name).to_owned();
        if cell.plug().is_some() {
            return Err(FasmppError::RegionPlug { cell: name });
        }
        let bel = cell
            .bel
            .ok_or_else(|| FasmError::UnplacedCell { cell: name.clone() })?;
        let site = self.names.site_name(bel);
        let site = site.ok_or_else(|| FasmppError::BelWithoutSite {
            bel: bel_name(self.ctx, bel),
            cell: name,
        })?;
        let site = self.device.site(site);
        Ok(site.expect("a device has each site of its FASM section"))
    }

    fn cell(&self, cell: &CellInfo) -> Result<PhysicalCell, FasmppError> {
        let site = self.site(cell)?;
        let mut features = cell_features(self.ctx, self.names, cell)?;
        features.sort_by(|a, b| a.feature.cmp(&b.feature));
        let lines = fasm::parse(&fasm_text(&features)?).expect("`fasm_text` writes FASM");
        Ok(PhysicalCell {
            name: self.ctx.name_of(cell.name).to_owned(),
            site,
            lines: (lines.into_iter())
                .filter_map(|line| line.set_feature)
                .map(|feature| self.in_site(&feature, site, cell))
                .collect::<Result<_, _>>()?,
        })
    }

    /// `feature` of `cell` with the name that `site` gives it.
    fn in_site(
        &self,
        feature: &fasm::SetFeature,
        site: SiteId,
        cell: &CellInfo,
    ) -> Result<Line, FasmppError> {
        let found = self.device.find_site_feature(feature.feature());
        let found = found.filter(|found| found.site == site).ok_or_else(|| {
            FasmppError::FeatureOfOtherSite {
                feature: feature.feature().to_owned(),
                cell: self.ctx.name_of(cell.name).to_owned(),
                site: self.device.site_name(site).to_owned(),
            }
        })?;
        Ok(feature.renamed(found.name).into())
    }

    fn pin(&self, pin: CellPin) -> Pin {
        Pin {
            instance: (self.ctx.name_of(self.ctx.design.cell(pin.cell).name)).to_owned(),
            name: self.ctx.name_of(pin.port).to_owned(),
        }
    }

    /// The driver pin of `net`, or the constant that the site of the driver holds it at.
    fn driver(&self, net: &NetInfo) -> Result<NetDriver, FasmppError> {
        let driver = net.driver().ok_or_else(|| FasmppError::UndrivenNet {
            net: self.ctx.name_of(net.name).to_owned(),
        })?;
        let site = self.site(self.ctx.design.cell(driver.cell))?;
        let wire = self.device.pin(site, self.ctx.name_of(driver.port));
        let constant = wire.ok().and_then(|wire| self.device.tie_off(wire));
        Ok(match constant {
            Some(constant) => NetDriver::Constant(constant),
            None => NetDriver::Pin(self.pin(driver)),
        })
    }

    fn net(&self, net: &NetInfo) -> Result<PhysicalNet, FasmppError> {
        let sinks = net.users().iter().filter(|user| user.is_valid());
        let mut sinks: Vec<Pin> = sinks.map(|&user| self.pin(user)).collect();
        sinks.sort();
        let mut pips: Vec<PipId> = (net.wires.values())
            .filter_map(|binding| binding.pip)
            .collect();
        pips.sort_unstable();
        Ok(PhysicalNet {
            name: self.ctx.name_of(net.name).to_owned(),
            driver: self.driver(net)?,
            sinks,
            pips,
        })
    }
}

/// Fails if a net uses a pseudo-pip chain, whose feature belongs to no one pip.
fn no_pseudo_pips(ctx: &Context) -> Result<(), FasmppError> {
    for (_, net) in ctx.design.iter_alive_nets() {
        for pip in net.wires.values().filter_map(|binding| binding.pip) {
            if ctx.chipdb().pseudo_pip(pip)? != PseudoPip::Normal {
                return Err(FasmppError::PseudoPipChain {
                    pip: pip_name(ctx, pip),
                    net: ctx.name_of(net.name).to_owned(),
                });
            }
        }
    }
    Ok(())
}
