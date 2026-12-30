// RUN: opt --technology=../../technologies/xc7 --passes=map-memories,canonicalize %s | FileCheck %s

// CHECK-LABEL: hw.module @one_address(
// CHECK: [[CLOCK:%.+]] = seq.from_clock %clk
// CHECK: [[DATA:%.+]] = hw.instance "m.0.0" @"$lut_ram_single"<ADDRESS: i32 = 5, WIDTH: i32 = 8>(CLK: [[CLOCK]]: i1, ADDR_A: %a: i5, WD: %d: i8, WE: %we: i1) -> (RD_A: i8)
// CHECK: hw.output [[DATA]]
hw.module @one_address(in %clk : !seq.clock, in %a : i5, in %d : i8, in %we : i1, out q : i8) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 8>
  %0 = seq.firmem.read_port %m[%a], clock %clk : <32 x 8>
  seq.firmem.write_port %m[%a] = %d, clock %clk enable %we : <32 x 8>
  hw.output %0 : i8
}

// CHECK-LABEL: hw.module @two_addresses(
// CHECK: hw.instance "m.0.0" @"$lut_ram_simple_dual"<ADDRESS: i32 = 5, WIDTH: i32 = 6>(CLK: {{%.+}}: i1, ADDR_W: %w: i5, WD: %d: i6, WE: %we: i1, ADDR_R: %r: i5) -> (RD_R: i6)
hw.module @two_addresses(in %clk : !seq.clock, in %w : i5, in %r : i5, in %d : i6, in %we : i1, out q : i6) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 6>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <32 x 6>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <32 x 6>
  hw.output %0 : i6
}

// CHECK-LABEL: hw.module @width_split(
// CHECK-DAG: [[UPPER:%.+]] = comb.extract %d from 6
// CHECK-DAG: [[PADDED:%.+]] = comb.concat %c0_i2, [[UPPER]] : i2, i4
// CHECK-DAG: [[LOW:%.+]] = hw.instance "m.0.0" @"$lut_ram_simple_dual"<ADDRESS: i32 = 5, WIDTH: i32 = 6>
// CHECK-DAG: [[HIGH:%.+]] = hw.instance "m.0.1" @"$lut_ram_simple_dual"<ADDRESS: i32 = 5, WIDTH: i32 = 6>({{.+}}WD: [[PADDED]]: i6,
// CHECK: [[TOP:%.+]] = comb.extract [[HIGH]] from 0 : (i6) -> i4
// CHECK: [[WORD:%.+]] = comb.concat [[TOP]], [[LOW]] : i4, i6
// CHECK: hw.output [[WORD]]
hw.module @width_split(in %clk : !seq.clock, in %w : i5, in %r : i5, in %d : i10, in %we : i1, out q : i10) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 10>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <32 x 10>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <32 x 10>
  hw.output %0 : i10
}

// CHECK-LABEL: hw.module @depth_split(
// CHECK: [[TOP:%.+]] = comb.extract %w from 6
// CHECK: [[BOTTOM:%.+]] = comb.xor {{(bin )?}}[[TOP]], %true
// CHECK: [[FIRST:%.+]] = comb.and {{(bin )?}}%we, [[BOTTOM]]
// CHECK: [[SECOND:%.+]] = comb.and {{(bin )?}}%we, [[TOP]]
// CHECK: [[LOW:%.+]] = hw.instance "m.0.0" {{.+}}WE: [[FIRST]]: i1
// CHECK: [[HIGH:%.+]] = hw.instance "m.0.1" {{.+}}WE: [[SECOND]]: i1
// CHECK: [[SELECT:%.+]] = comb.extract %r from 6
// CHECK: comb.mux {{(bin )?}}[[SELECT]], [[HIGH]], [[LOW]] : i3
hw.module @depth_split(in %clk : !seq.clock, in %w : i7, in %r : i7, in %d : i3, in %we : i1, out q : i3) {
  %m = seq.firmem 0, 1, old, port_order : <128 x 3>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <128 x 3>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we : <128 x 3>
  hw.output %0 : i3
}

// CHECK-LABEL: hw.module @masked(
// CHECK: hw.instance "m.0.0" {{.+}}WE: [[FIRST:%.+]]: i1, ADDR_R
// CHECK: hw.instance "m.0.1" {{.+}}WE: [[SECOND:%.+]]: i1, ADDR_R
// CHECK-DAG: [[LOW:%.+]] = comb.extract %mask from 0
// CHECK-DAG: [[HIGH:%.+]] = comb.extract %mask from 1
// CHECK-DAG: [[FIRST]] = comb.and {{(bin )?}}%we, [[LOW]]
// CHECK-DAG: [[SECOND]] = comb.and {{(bin )?}}%we, [[HIGH]]
hw.module @masked(in %clk : !seq.clock, in %w : i5, in %r : i5, in %d : i10, in %we : i1, in %mask : i2, out q : i10) {
  %m = seq.firmem 0, 1, old, port_order : <32 x 10, mask 2>
  %0 = seq.firmem.read_port %m[%r], clock %clk : <32 x 10, mask 2>
  seq.firmem.write_port %m[%w] = %d, clock %clk enable %we mask %mask : <32 x 10, mask 2>, i2
  hw.output %0 : i10
}

// CHECK-LABEL: hw.module @exclusive_writes(
// CHECK-DAG: [[ADDRESS:%.+]] = comb.mux {{(bin )?}}{{%.+}}, %b, %a : i5
// CHECK-DAG: [[DATA:%.+]] = comb.mux {{(bin )?}}{{%.+}}, %e, %d : i6
// CHECK: hw.instance "m.0.0" {{.+}}ADDR_W: [[ADDRESS]]: i5, WD: [[DATA]]: i6, WE: %true: i1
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

// CHECK-LABEL: hw.module @contents(
// CHECK: hw.instance "m.0.0" @"$lut_ram_single{{.*}}"<ADDRESS: i32 = 5, WIDTH: i32 = 8, CONTENTS: i256 = 33022>
hw.module @contents(in %clk : !seq.clock, in %a : i2, in %d : i8, in %we : i1, out q : i8) {
  %c0 = hw.constant 0 : i3
  %b = comb.concat %c0, %a : i3, i2
  %m = seq.firmem 0, 1, old, port_order {init = #seq.firmem.init<"eisenjoch_contents", true, true>, eisenjoch.contents = "xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx1000000x11111110"} : <32 x 8>
  %0 = seq.firmem.read_port %m[%b], clock %clk : <32 x 8>
  seq.firmem.write_port %m[%b] = %d, clock %clk enable %we : <32 x 8>
  hw.output %0 : i8
}
