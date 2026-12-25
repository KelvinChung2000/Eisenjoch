// RUN: opt --passes=map-truth-tables %s | FileCheck %s

// CHECK-LABEL: hw.module @inverter(
// CHECK: %[[Y:.+]] = hw.instance "lut_0" @[[LUT:.+]]<WIDTH: i32 = 1, LUT: i2 = 1>(A: %a: i1) -> (Y: i1)
// CHECK: hw.output %[[Y]] : i1
hw.module @inverter(in %a : i1, out y : i1) {
  %0 = comb.truth_table %a -> [true, false]
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @three_inputs(
// CHECK: [[WORD:%.+]] = comb.concat %c, %a, %b : i1, i1, i1
// CHECK: hw.instance "lut_0" @{{.+}}<WIDTH: i32 = 3, LUT: i8 = 18>(A: [[WORD]]: i3) -> (Y: i1)
hw.module @three_inputs(in %a : i1, in %b : i1, in %c : i1, out y : i1) {
  %0 = comb.truth_table %c, %a, %b -> [false, true, false, false, true, false, false, false]
  hw.output %0 : i1
}

// CHECK: hw.module.extern @[[LUT]]<WIDTH: i32, LUT: i2>(in %A : i1, out Y : i1) attributes {verilogName = "$lut"}
