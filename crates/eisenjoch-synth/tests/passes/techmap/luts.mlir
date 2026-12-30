// RUN: opt --technology=../../technologies/xc7 --passes=techmap{map=cells} %s | FileCheck %s

hw.module.extern @lut2<"WIDTH": i32, "LUT": i4>(in %a "A" : i2, out "Y" : i1) attributes {verilogName = "$lut"}
hw.module.extern @lut7<"WIDTH": i32, "LUT": i128>(in %a "A" : i7, out "Y" : i1) attributes {verilogName = "$lut"}
hw.module.extern @lut10<"WIDTH": i32, "LUT": i1024>(in %a "A" : i10, out "Y" : i1) attributes {verilogName = "$lut"}

// CHECK-LABEL: hw.module @one_table(
// CHECK: %y.O = hw.instance "y" @LUT2<INIT: i4 = 2>(I0: [[LOW:%.+]]: i1, I1: [[HIGH:%.+]]: i1) -> (O: i1)
hw.module @one_table(in %a : i2, out y : i1) {
  %0 = hw.instance "y" @lut2<"WIDTH": i32 = 2, "LUT": i4 = 2>(A: %a: i2) -> (Y: i1)
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @template_with_generic_cells(
// CHECK: [[LOW:%.+]] = hw.instance "y.genblk1.lut0" @LUT6<INIT: i64 = 5>(
// CHECK: [[HIGH:%.+]] = hw.instance "y.genblk1.lut1" @LUT6<INIT: i64 = 3>(
// CHECK: hw.instance "y.genblk1.mux7" @MUXF7(I0: [[LOW]]: i1, I1: [[HIGH]]: i1, S: {{%.+}}: i1) -> (O: i1)
hw.module @template_with_generic_cells(in %a : i7, out y : i1) {
  %0 = hw.instance "y" @lut7<"WIDTH": i32 = 7, "LUT": i128 = 55340232221128654853>(A: %a: i7) -> (Y: i1)
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @every_template_fails(
// CHECK: hw.instance "y" @lut10<
hw.module @every_template_fails(in %a : i10, out y : i1) {
  %0 = hw.instance "y" @lut10<"WIDTH": i32 = 10, "LUT": i1024 = 1>(A: %a: i10) -> (Y: i1)
  hw.output %0 : i1
}
