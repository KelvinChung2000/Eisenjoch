// RUN: opt --technology=../../technologies/xc7 --passes=allocate-dsps,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @above_one_dsp(
// CHECK: [[V0:%.+]] = comb.extract %a from 19 : (i20) -> i1
// CHECK-NEXT: [[V1:%.+]] = comb.replicate [[V0]] : (i1) -> i26
// CHECK-NEXT: [[V2:%.+]] = comb.concat [[V1]], %a : i26, i20
// CHECK-NEXT: [[V3:%.+]] = comb.extract %b from 25 : (i26) -> i1
// CHECK-NEXT: [[V4:%.+]] = comb.replicate [[V3]] : (i1) -> i20
// CHECK-NEXT: [[V5:%.+]] = comb.concat [[V4]], %b : i20, i26
// CHECK-NEXT: [[V6:%.+]] = comb.mul [[V2]], [[V5]] : i46
// CHECK-NEXT: hw.output [[V6]] : i46
hw.module @above_one_dsp(in %a : i20, in %b : i26, out y : i46) {
  %a_sign = comb.extract %a from 19 : (i20) -> i1
  %a_signs = comb.replicate %a_sign : (i1) -> i26
  %a_wide = comb.concat %a_signs, %a : i26, i20
  %b_sign = comb.extract %b from 25 : (i26) -> i1
  %b_signs = comb.replicate %b_sign : (i1) -> i20
  %b_wide = comb.concat %b_signs, %b : i20, i26
  %product = comb.mul %a_wide, %b_wide : i46
  hw.output %product : i46
}
