// RUN: opt --technology=technologies/xc7 --passes=map-memories,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @one_address(
// CHECK: [[CLOCK:%.+]] = seq.from_clock %clk
// CHECK: [[DATA:%.+]] = hw.instance "m.0.0" @"$__XILINX_LUTRAM_SP_"<OPTION_ABITS: i32 = 5, WIDTH: i32 = 8, BITS_USED: i8 = -1, INIT: i256 = 0>(PORT_RW_CLK: [[CLOCK]]: i1, PORT_RW_ADDR: %a: i5, PORT_RW_WR_DATA: %d: i8, PORT_RW_WR_EN: %we: i1) -> (PORT_RW_RD_DATA: i8)
// CHECK: hw.output [[DATA]]
hw.module @one_address(in %clk : !seq.clock, in %a : i5, in %d : i8, in %we : i1, out q : i8) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 8>
  %0 = seq.firmem.read_port %m[%a], clock %clk : <32 x 8>
  seq.firmem.write_port %m[%a] = %d, clock %clk enable %we : <32 x 8>
  hw.output %0 : i8
}

// CHECK-LABEL: hw.module @two_addresses(
// CHECK: hw.instance "m.0.0" @"$__XILINX_LUTRAM_SDP_"<OPTION_ABITS: i32 = 5, WIDTH: i32 = 6, BITS_USED: i6 = -1, INIT: i192 = 0>(PORT_W_CLK: {{%.+}}: i1, PORT_W_ADDR: %w: i5, PORT_W_WR_DATA: %d: i6, PORT_W_WR_EN: %we: i1, PORT_R_ADDR: %r: i5) -> (PORT_R_RD_DATA: i6)
hw.module @two_addresses(in %clk : !seq.clock, in %w : i5, in %r : i5, in %d : i6, in %we : i1, out q : i6) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 6>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <32 x 6>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <32 x 6>
  hw.output %0 : i6
}

// CHECK-LABEL: hw.module @width_split(
// CHECK: [[LOW:%.+]] = hw.instance "m.0.0" @"$__XILINX_LUTRAM_SDP_"<OPTION_ABITS: i32 = 5, WIDTH: i32 = 6, BITS_USED: i6 = -1,
// CHECK: [[HIGH:%.+]] = hw.instance "m.0.1" @"$__XILINX_LUTRAM_SDP_"<OPTION_ABITS: i32 = 5, WIDTH: i32 = 6, BITS_USED: i6 = 3,
// CHECK: [[TOP:%.+]] = comb.extract [[HIGH]] from 0 : (i6) -> i2
// CHECK: [[WORD:%.+]] = comb.concat [[TOP]], [[LOW]] : i2, i6
// CHECK: hw.output [[WORD]]
hw.module @width_split(in %clk : !seq.clock, in %w : i5, in %r : i5, in %d : i8, in %we : i1, out q : i8) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 8>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <32 x 8>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <32 x 8>
  hw.output %0 : i8
}

// CHECK-LABEL: hw.module @depth_split(
// CHECK: [[TOP:%.+]] = comb.extract %w from 6
// CHECK: [[BOTTOM:%.+]] = comb.xor {{(bin )?}}[[TOP]], %true
// CHECK: [[FIRST:%.+]] = comb.and {{(bin )?}}%we, [[BOTTOM]]
// CHECK: [[SECOND:%.+]] = comb.and {{(bin )?}}%we, [[TOP]]
// CHECK: [[LOW:%.+]] = hw.instance "m.0.0" {{.+}}PORT_W_WR_EN: [[FIRST]]: i1
// CHECK: [[HIGH:%.+]] = hw.instance "m.0.1" {{.+}}PORT_W_WR_EN: [[SECOND]]: i1
// CHECK: [[SELECT:%.+]] = comb.extract %r from 6
// CHECK: comb.mux {{(bin )?}}[[SELECT]], [[HIGH]], [[LOW]] : i3
hw.module @depth_split(in %clk : !seq.clock, in %w : i7, in %r : i7, in %d : i3, in %we : i1, out q : i3) {
  %m = seq.firmem 0, 1, old, port_order : <128 x 3>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <128 x 3>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <128 x 3>
  hw.output %0 : i3
}

// CHECK-LABEL: hw.module @masked(
// CHECK: hw.instance "m.0.0" {{.+}}BITS_USED: i6 = 7,{{.+}}PORT_W_WR_EN: [[FIRST:%.+]]: i1, PORT_R_ADDR
// CHECK: hw.instance "m.0.1" {{.+}}BITS_USED: i6 = 7,{{.+}}PORT_W_WR_EN: [[SECOND:%.+]]: i1, PORT_R_ADDR
// CHECK-DAG: [[LOW:%.+]] = comb.extract %mask from 0
// CHECK-DAG: [[HIGH:%.+]] = comb.extract %mask from 1
// CHECK-DAG: [[FIRST]] = comb.and {{(bin )?}}%we, [[LOW]]
// CHECK-DAG: [[SECOND]] = comb.and {{(bin )?}}%we, [[HIGH]]
hw.module @masked(in %clk : !seq.clock, in %w : i5, in %r : i5, in %d : i6, in %we : i1, in %mask : i2, out q : i6) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 6, mask 2>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <32 x 6, mask 2>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we mask %mask : <32 x 6, mask 2>, i2
  hw.output %0 : i6
}

// CHECK-LABEL: hw.module @exclusive_writes(
// CHECK-DAG: [[ADDRESS:%.+]] = comb.mux {{(bin )?}}{{%.+}}, %b, %a : i5
// CHECK-DAG: [[DATA:%.+]] = comb.mux {{(bin )?}}{{%.+}}, %e, %d : i6
// CHECK: hw.instance "m.0.0" {{.+}}PORT_W_ADDR: [[ADDRESS]]: i5, PORT_W_WR_DATA: [[DATA]]: i6, PORT_W_WR_EN: %true: i1
// CHECK-NOT: hw.instance
hw.module @exclusive_writes(in %clk : !seq.clock, in %a : i5, in %b : i5, in %r : i5, in %d : i6, in %e : i6, in %s : i1, out q : i6) {
  %true = hw.constant true
  %0 = comb.xor %s, %true : i1
  %m = seq.firmem 0, 1, old, port_order : <32 x 6>
  %1 = seq.firmem.read_port %m[%r], clock %clk : <32 x 6>
  seq.firmem.write_port %m[%a] = %d, clock %clk enable %s : <32 x 6>
  seq.firmem.write_port %m[%b] = %e, clock %clk enable %0 : <32 x 6>
  hw.output %1 : i6
}

// CHECK-LABEL: hw.module @cheaper_in_registers(
// CHECK: seq.firmem 0, 1, old, port_order : <2 x 1>
// CHECK-NOT: hw.instance
hw.module @cheaper_in_registers(in %clk : !seq.clock, in %w : i1, in %r : i1, in %d : i1, in %we : i1, out q : i1) {
  %m = seq.firmem 0, 1, old, port_order : <2 x 1>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <2 x 1>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <2 x 1>
  hw.output %0 : i1
}
