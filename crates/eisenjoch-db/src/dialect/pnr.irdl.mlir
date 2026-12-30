irdl.dialect @pnr {
  irdl.type @net
  irdl.attribute @bits {
    %digits = irdl.base "#builtin.string"
    irdl.parameters(digits: %digits)
  }
  irdl.operation @design {
    %sym = irdl.base "#builtin.string"
    %settings = irdl.base "#builtin.dictionary"
    %attributes = irdl.base "#builtin.dictionary"
    irdl.attributes { "sym" = %sym, "settings" = %settings, "attributes" = %attributes }
  }
  irdl.operation @sdc {
    %text = irdl.base "#builtin.string"
    irdl.attributes { "text" = %text }
  }
  irdl.operation @region {
    %sym = irdl.base "#builtin.string"
    %rectangles = irdl.base "#builtin.array"
    irdl.attributes { "sym" = %sym, "rectangles" = %rectangles }
  }
  irdl.operation @constant {
    %net = irdl.base @pnr::@net
    %value = irdl.base "#builtin.integer"
    irdl.attributes { "value" = %value }
    irdl.results(net: %net)
  }
  irdl.operation @undefined {
    %net = irdl.base @pnr::@net
    irdl.results(net: %net)
  }
  irdl.operation @undriven {
    %net = irdl.base @pnr::@net
    irdl.results(net: %net)
  }
  irdl.operation @input {
    %net = irdl.base @pnr::@net
    %sym = irdl.base "#builtin.string"
    irdl.attributes { "sym" = %sym }
    irdl.results(bits: variadic %net)
  }
  irdl.operation @output {
    %net = irdl.base @pnr::@net
    %sym = irdl.base "#builtin.string"
    irdl.attributes { "sym" = %sym }
    irdl.operands(bits: variadic %net)
  }
  irdl.operation @inout {
    %net = irdl.base @pnr::@net
    %sym = irdl.base "#builtin.string"
    irdl.attributes { "sym" = %sym }
    irdl.operands(bits: variadic %net)
  }
  irdl.operation @cell {
    %net = irdl.base @pnr::@net
    %sym = irdl.base "#builtin.string"
    %type = irdl.base "#builtin.string"
    %inputs = irdl.base "#builtin.array"
    %inouts = irdl.base "#builtin.array"
    %outputs = irdl.base "#builtin.array"
    %parameters = irdl.base "#builtin.dictionary"
    %attributes = irdl.base "#builtin.dictionary"
    irdl.attributes {
      "sym" = %sym, "type" = %type, "inputs" = %inputs, "inouts" = %inouts,
      "outputs" = %outputs, "parameters" = %parameters, "attributes" = %attributes
    }
    irdl.operands(pins: variadic %net)
    irdl.results(drives: variadic %net)
  }
  irdl.operation @net_name {
    %net = irdl.base @pnr::@net
    %sym = irdl.base "#builtin.string"
    %attributes = irdl.base "#builtin.dictionary"
    irdl.attributes { "sym" = %sym, "attributes" = %attributes }
    irdl.operands(bits: variadic %net)
  }
  irdl.operation @place {
    %cell = irdl.base "#builtin.string"
    %bel = irdl.base "#builtin.string"
    %strength = irdl.base "#builtin.string"
    irdl.attributes { "cell" = %cell, "bel" = %bel, "strength" = %strength }
  }
  irdl.operation @cluster {
    %cell = irdl.base "#builtin.string"
    %root = irdl.base "#builtin.string"
    %x = irdl.base "#builtin.integer"
    %y = irdl.base "#builtin.integer"
    %z = irdl.base "#builtin.integer"
    %absolute_z = irdl.base "#builtin.integer"
    irdl.attributes {
      "cell" = %cell, "root" = %root, "x" = %x, "y" = %y, "z" = %z, "absolute_z" = %absolute_z
    }
  }
  irdl.operation @confine_cell {
    %cell = irdl.base "#builtin.string"
    %region = irdl.base "#builtin.string"
    irdl.attributes { "cell" = %cell, "region" = %region }
  }
  irdl.operation @confine_net {
    %net = irdl.base @pnr::@net
    %region = irdl.base "#builtin.string"
    irdl.attributes { "region" = %region }
    irdl.operands(net: %net)
  }
  irdl.operation @clock {
    %net = irdl.base @pnr::@net
    %period = irdl.base "#builtin.integer"
    irdl.attributes { "period_ps" = %period }
    irdl.operands(net: %net)
  }
  irdl.operation @route {
    %net = irdl.base @pnr::@net
    %strength = irdl.base "#builtin.string"
    %wires = irdl.base "#builtin.array"
    %pips = irdl.base "#builtin.array"
    irdl.attributes { "strength" = %strength, "wires" = %wires, "pips" = %pips }
    irdl.operands(net: %net)
  }
}
