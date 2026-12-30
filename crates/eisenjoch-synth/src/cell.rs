use std::collections::{HashMap, HashSet};

use crate::ffi::{Handle, MlirAttribute, MlirStringRef};
use crate::lower::Quoted;
use crate::operation::{Operation, Value};
use crate::view::{Constant, Design, Direction, HwModule};

/// The ports and the parameters of a declared module.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Interface {
    /// The name in Verilog, which several declarations can share.
    pub(crate) module: String,
    pub(crate) inputs: Vec<(String, u32)>,
    pub(crate) outputs: Vec<(String, u32)>,
    pub(crate) parameters: Vec<(String, ParameterType)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ParameterType {
    Integer { width: u32 },
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Setting {
    Integer(Constant),
    Text(String),
}

impl Setting {
    pub(crate) fn parameter_type(&self) -> ParameterType {
        match self {
            Self::Integer(constant) => ParameterType::Integer {
                width: constant.width,
            },
            Self::Text(_) => ParameterType::Text,
        }
    }
}

/// An instance of a declared module.
#[derive(Clone, Debug)]
pub(crate) struct Cell<'m> {
    pub(crate) module: String,
    pub(crate) inputs: Vec<(String, Value<'m>)>,
    pub(crate) outputs: Vec<(String, u32)>,
    pub(crate) parameters: Vec<(String, Setting)>,
}

impl<'m> Cell<'m> {
    pub(crate) fn interface(&self, width: impl Fn(Value<'m>) -> u32) -> Interface {
        let inputs = self.inputs.iter();
        let parameters = self.parameters.iter();
        Interface {
            module: self.module.clone(),
            inputs: inputs
                .map(|(name, value)| (name.clone(), width(*value)))
                .collect(),
            outputs: self.outputs.clone(),
            parameters: parameters
                .map(|(name, setting)| (name.clone(), setting.parameter_type()))
                .collect(),
        }
    }
}

/// The modules that a design declares without a body, and the names that it uses.
pub(crate) struct Declarations<'m> {
    design: Operation<'m>,
    interfaces: HashMap<String, Interface>,
    symbols: HashMap<Interface, String>,
    taken: HashSet<String>,
}

impl<'m> Declarations<'m> {
    pub(crate) fn of(design: &Design<'m>) -> Self {
        let design = design.operation();
        let mut declarations = Self {
            design,
            interfaces: HashMap::new(),
            symbols: HashMap::new(),
            taken: HashSet::new(),
        };
        for operation in design.body() {
            let Some(symbol) = operation.string(HwModule::SYMBOL) else {
                continue;
            };
            declarations.taken.insert(symbol.to_owned());
            if is_plain_declaration(operation) {
                declarations.record(symbol, interface(operation));
            }
        }
        declarations
    }

    fn record(&mut self, symbol: &str, interface: Interface) {
        self.symbols.insert(interface.clone(), symbol.to_owned());
        self.interfaces.insert(symbol.to_owned(), interface);
    }

    /// The cell that an op instantiates, unless the design holds its Verilog text or
    /// its body.
    pub(crate) fn cell(&self, instance: Operation<'m>) -> Option<Cell<'m>> {
        if instance.name() != "hw.instance" {
            return None;
        }
        let api = instance.api;
        let symbol =
            unsafe { (api.mlirSymbolRefAttrGetRootReference)(instance.required("moduleName")) };
        let interface = self.interfaces.get(unsafe { symbol.str() })?;
        let inputs = interface.inputs.iter().map(|(name, _)| name.clone());
        let parameters = instance.elements("parameters");
        Some(Cell {
            module: interface.module.clone(),
            inputs: inputs.zip(instance.operands()).collect(),
            outputs: interface.outputs.clone(),
            parameters: parameters
                .map(|parameter| named_setting(instance, parameter))
                .collect(),
        })
    }

    /// The symbol of the declaration of `interface`, which the design has from then on.
    pub(crate) fn declare(&mut self, interface: &Interface) -> String {
        if let Some(symbol) = self.symbols.get(interface) {
            return symbol.clone();
        }
        let numbered = (1..).map(|number| format!("{}.{number}", interface.module));
        let symbol = [interface.module.clone()]
            .into_iter()
            .chain(numbered)
            .find(|symbol| !self.taken.contains(symbol))
            .expect("there is a number for every declaration");
        self.append(&symbol, &declaration(&symbol, interface));
        self.record(&symbol, interface.clone());
        symbol
    }

    /// The symbol of the module that holds a latch of `width` bits.
    pub(crate) fn declare_latch(&mut self, width: u32) -> String {
        let symbol = latch_symbol(width);
        if !self.taken.contains(&symbol) {
            self.append(&symbol, &latch_declaration(width));
        }
        symbol
    }

    fn append(&mut self, symbol: &str, declaration: &str) {
        let api = self.design.api;
        let text = format!("{declaration}\0");
        unsafe {
            let context = (api.mlirOperationGetContext)(self.design.raw);
            let source = MlirStringRef::new(&text[..text.len() - 1]);
            let operation =
                (api.mlirOperationCreateParse)(context, source, MlirStringRef::new(symbol));
            assert!(!operation.is_null(), "MLIR parses each declaration");
            (api.mlirBlockAppendOwnedOperation)(self.design.body_block(), operation);
        }
        self.taken.insert(symbol.to_owned());
    }

    /// As [`Self::declare`], for a declaration of another design.
    pub(crate) fn adopt(&mut self, foreign: Operation<'_>) -> String {
        if is_plain_declaration(foreign) {
            return self.declare(&interface(foreign));
        }
        let symbol = foreign
            .string(HwModule::SYMBOL)
            .expect("a declaration has a name");
        if self.taken.insert(symbol.to_owned()) {
            let api = foreign.api;
            unsafe {
                let copy = (api.mlirOperationClone)(foreign.raw);
                (api.mlirBlockAppendOwnedOperation)(self.design.body_block(), copy);
            }
        }
        symbol.to_owned()
    }

    /// Removes the declarations that no instance refers to and that `is_obsolete` takes.
    pub(crate) fn remove_unused(self, is_obsolete: impl Fn(&str) -> bool) {
        let used: HashSet<_> = HwModule::defined_in(self.design)
            .flat_map(HwModule::instances)
            .collect();
        let unused: Vec<_> = self
            .design
            .body()
            .filter(|operation| operation.name() == HwModule::DECLARATION)
            .filter(|operation| {
                let symbol = operation.string(HwModule::SYMBOL);
                let symbol = symbol.expect("a declaration has a name");
                let interface = self.interfaces.get(symbol);
                let module = interface.map_or(symbol, |interface| &interface.module);
                !used.contains(symbol) && is_obsolete(module)
            })
            .collect();
        for Operation { api, raw, .. } in unused {
            unsafe {
                (api.mlirOperationRemoveFromParent)(raw);
                (api.mlirOperationDestroy)(raw);
            }
        }
    }
}

pub(crate) fn latch_symbol(width: u32) -> String {
    format!("{}{width}", HwModule::LATCH)
}

pub(crate) fn latch_declaration(width: u32) -> String {
    let symbol = latch_symbol(width);
    let last = width - 1;
    let definition = format!(
        "module {symbol}(input en, input [{last}:0] d, output reg [{last}:0] q);\n  \
         always_latch if (en) q = d;\n\
         endmodule\n"
    );
    format!(
        "hw.module.extern @{symbol}(in %en \"en\" : i1, in %d \"d\" : i{width}, \
         out \"q\" : i{width}) attributes {{{} = {}}}",
        HwModule::DEFINITION,
        Quoted(&definition),
    )
}

fn is_plain_declaration(operation: Operation<'_>) -> bool {
    operation.name() == HwModule::DECLARATION && operation.attribute(HwModule::DEFINITION).is_none()
}

fn interface(declaration: Operation<'_>) -> Interface {
    let api = declaration.api;
    let mut interface = Interface {
        module: declaration.module_name().to_owned(),
        inputs: Vec::new(),
        outputs: Vec::new(),
        parameters: declaration
            .elements("parameters")
            .map(|parameter| unsafe {
                let name = (api.hwParamDeclAttrGetName)(parameter).str().to_owned();
                let ty = (api.hwParamDeclAttrGetType)(parameter);
                let ty = match (api.mlirTypeIsAInteger)(ty) {
                    true => ParameterType::Integer {
                        width: (api.mlirIntegerTypeGetWidth)(ty),
                    },
                    false => ParameterType::Text,
                };
                (name, ty)
            })
            .collect(),
    };
    for (name, direction, ty) in declaration.port_types() {
        let width = unsafe { (api.mlirIntegerTypeGetWidth)(ty) };
        match direction {
            Direction::Input => interface.inputs.push((name.to_owned(), width)),
            Direction::Output => interface.outputs.push((name.to_owned(), width)),
        }
    }
    interface
}

/// The attributes that an instance has in Verilog.
pub(crate) fn verilog_attributes(instance: Operation<'_>) -> Vec<(String, Setting)> {
    if instance.attribute(HwModule::VERILOG_ATTRIBUTES).is_none() {
        return Vec::new();
    }
    let attributes = instance.elements(HwModule::VERILOG_ATTRIBUTES);
    attributes
        .map(|attribute| named_setting(instance, attribute))
        .collect()
}

fn named_setting(instance: Operation<'_>, parameter: MlirAttribute) -> (String, Setting) {
    let name = unsafe { (instance.api.hwParamDeclAttrGetName)(parameter).str() };
    (name.to_owned(), setting(instance, parameter))
}

fn setting(instance: Operation<'_>, parameter: MlirAttribute) -> Setting {
    let api = instance.api;
    unsafe {
        let value = (api.hwParamDeclAttrGetValue)(parameter);
        match (api.mlirAttributeIsAString)(value) {
            true => Setting::Text((api.mlirStringAttrGetValue)(value).str().to_owned()),
            false => Setting::Integer(Constant::read(api, value)),
        }
    }
}

fn declaration(symbol: &str, interface: &Interface) -> String {
    let inputs = interface.inputs.iter().enumerate();
    let inputs = inputs.map(|(at, (name, width))| format!("in %p{at} {} : i{width}", Quoted(name)));
    let outputs = interface.outputs.iter();
    let outputs = outputs.map(|(name, width)| format!("out {} : i{width}", Quoted(name)));
    let ports: Vec<_> = inputs.chain(outputs).collect();
    let parameters = interface.parameters.iter().map(|(name, ty)| match ty {
        ParameterType::Integer { width } => format!("{}: i{width}", Quoted(name)),
        ParameterType::Text => format!("{}: none", Quoted(name)),
    });
    let parameters: Vec<_> = parameters.collect();
    let parameters = match parameters.is_empty() {
        true => String::new(),
        false => format!("<{}>", parameters.join(", ")),
    };
    format!(
        "hw.module.extern @{}{parameters}({}) attributes {{verilogName = {}}}",
        Quoted(symbol),
        ports.join(", "),
        Quoted(&interface.module),
    )
}
