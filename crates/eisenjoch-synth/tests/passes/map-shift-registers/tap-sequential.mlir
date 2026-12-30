// RUN: opt --technology=../../technologies/xc7 --passes=map-shift-registers,remove-unused-state,canonicalize,cse %s | FileCheck %s

// CHECK-LABEL: hw.module @mux_tree(
// CHECK: hw.instance "r4" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: %d: i1, TAP: [[TAP:%.+]]: i4) -> (Q: i1)
// CHECK-NOT: comb.mux
// CHECK: hw.output %r4.Q : i1
hw.module @mux_tree(in %clk : !seq.clock, in %d : i1, in %a : i2, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %r3 clock %clk : i1
  %a0 = comb.extract %a from 0 : (i2) -> i1
  %a1 = comb.extract %a from 1 : (i2) -> i1
  %low = comb.mux %a0, %r2, %r1 : i1
  %high = comb.mux %a0, %r4, %r3 : i1
  %0 = comb.mux %a1, %high, %low : i1
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @array(
// CHECK: hw.instance "r4[0]" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: {{%.+}}: i1, TAP: [[TAP:%.+]]: i4) -> (Q: i1)
// CHECK: hw.instance "r4[1]" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: {{%.+}}: i1, TAP: [[TAP:%.+]]: i4) -> (Q: i1)
// CHECK-NOT: hw.array_get
hw.module @array(in %clk : !seq.clock, in %d : i2, in %a : i2, out q : i2) {
  %r1 = seq.firreg %d clock %clk : i2
  %r2 = seq.firreg %r1 clock %clk : i2
  %r3 = seq.firreg %r2 clock %clk : i2
  %r4 = seq.firreg %r3 clock %clk : i2
  %0 = hw.array_create %r4, %r3, %r2, %r1 : i2
  %1 = hw.array_get %0[%a] : !hw.array<4xi2>, i2
  hw.output %1 : i2
}

// CHECK-LABEL: hw.module @three_stages(
// CHECK: [[HIGH:%.+]] = comb.extract %a from 1 : (i2) -> i1
// CHECK: [[TAP:%.+]] = comb.concat %c0_i2, [[HIGH]], {{%.+}} : i2, i1, i1
// CHECK: hw.instance "r3" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: %d: i1, TAP: [[TAP]]: i4) -> (Q: i1)
// CHECK-NOT: comb.mux
hw.module @three_stages(in %clk : !seq.clock, in %d : i1, in %a : i2, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %a0 = comb.extract %a from 0 : (i2) -> i1
  %a1 = comb.extract %a from 1 : (i2) -> i1
  %low = comb.mux %a0, %r2, %r1 : i1
  %0 = comb.mux %a1, %r3, %low : i1
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @fixed_row_before(
// CHECK: hw.instance "r3" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: %d: i1, TAP: %c2_i4: i4) -> (Q: i1)
// CHECK: hw.instance "r7" @"$shift_register_16"<FALLING: i1 = false, START: i16 = 0>(CLK: {{%.+}}: i1, EN: %true: i1, D: %r3.Q: i1, TAP: [[TAP:%.+]]: i4) -> (Q: i1)
hw.module @fixed_row_before(in %clk : !seq.clock, in %d : i1, in %a : i2, out q : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %r3 clock %clk : i1
  %r5 = seq.firreg %r4 clock %clk : i1
  %r6 = seq.firreg %r5 clock %clk : i1
  %r7 = seq.firreg %r6 clock %clk : i1
  %a0 = comb.extract %a from 0 : (i2) -> i1
  %a1 = comb.extract %a from 1 : (i2) -> i1
  %low = comb.mux %a0, %r5, %r4 : i1
  %high = comb.mux %a0, %r7, %r6 : i1
  %0 = comb.mux %a1, %high, %low : i1
  hw.output %0 : i1
}

// CHECK-LABEL: hw.module @other_reader(
// CHECK-NOT: hw.instance
// CHECK-COUNT-4: seq.firreg
hw.module @other_reader(in %clk : !seq.clock, in %d : i1, in %a : i2, out q : i1, out inner : i1) {
  %r1 = seq.firreg %d clock %clk : i1
  %r2 = seq.firreg %r1 clock %clk : i1
  %r3 = seq.firreg %r2 clock %clk : i1
  %r4 = seq.firreg %r3 clock %clk : i1
  %a0 = comb.extract %a from 0 : (i2) -> i1
  %a1 = comb.extract %a from 1 : (i2) -> i1
  %low = comb.mux %a0, %r2, %r1 : i1
  %high = comb.mux %a0, %r4, %r3 : i1
  %0 = comb.mux %a1, %high, %low : i1
  hw.output %0, %r2 : i1, i1
}

// The high bit of the tap chooses between two cells.
// CHECK-LABEL: hw.module @longer_than_a_cell(
// CHECK: [[TAP:%.+]] = comb.extract %a from 0 : (i7) -> i6
// CHECK: [[LOW:%.+]], [[LAST:%.+]] = hw.instance "r[63]" @"$shift_register"<{{.*}}DEPTH: i32 = 64{{.*}}>({{.*}}D: %d: i1, TAP: [[TAP]]: i6)
// CHECK: [[HIGH:%.+]], {{%.+}} = hw.instance "r[127]" @"$shift_register"<{{.*}}DEPTH: i32 = 64{{.*}}>({{.*}}D: [[LAST]]: i1, TAP: [[TAP]]: i6)
// CHECK: [[SELECT:%.+]] = comb.extract %a from 6 : (i7) -> i1
// CHECK: comb.mux {{(bin )?}}[[SELECT]], [[HIGH]], [[LOW]] : i1
// CHECK-NOT: seq.firreg
hw.module @longer_than_a_cell(in %clk : !seq.clock, in %d : i1, in %a : i7, out q : i1) {
  %r = seq.firreg %0 clock %clk : i128
  %0 = comb.concat %1, %d : i127, i1
  %1 = comb.extract %r from 0 : (i128) -> i127
  %s0 = comb.extract %r from 0 : (i128) -> i1
  %s1 = comb.extract %r from 1 : (i128) -> i1
  %s2 = comb.extract %r from 2 : (i128) -> i1
  %s3 = comb.extract %r from 3 : (i128) -> i1
  %s4 = comb.extract %r from 4 : (i128) -> i1
  %s5 = comb.extract %r from 5 : (i128) -> i1
  %s6 = comb.extract %r from 6 : (i128) -> i1
  %s7 = comb.extract %r from 7 : (i128) -> i1
  %s8 = comb.extract %r from 8 : (i128) -> i1
  %s9 = comb.extract %r from 9 : (i128) -> i1
  %s10 = comb.extract %r from 10 : (i128) -> i1
  %s11 = comb.extract %r from 11 : (i128) -> i1
  %s12 = comb.extract %r from 12 : (i128) -> i1
  %s13 = comb.extract %r from 13 : (i128) -> i1
  %s14 = comb.extract %r from 14 : (i128) -> i1
  %s15 = comb.extract %r from 15 : (i128) -> i1
  %s16 = comb.extract %r from 16 : (i128) -> i1
  %s17 = comb.extract %r from 17 : (i128) -> i1
  %s18 = comb.extract %r from 18 : (i128) -> i1
  %s19 = comb.extract %r from 19 : (i128) -> i1
  %s20 = comb.extract %r from 20 : (i128) -> i1
  %s21 = comb.extract %r from 21 : (i128) -> i1
  %s22 = comb.extract %r from 22 : (i128) -> i1
  %s23 = comb.extract %r from 23 : (i128) -> i1
  %s24 = comb.extract %r from 24 : (i128) -> i1
  %s25 = comb.extract %r from 25 : (i128) -> i1
  %s26 = comb.extract %r from 26 : (i128) -> i1
  %s27 = comb.extract %r from 27 : (i128) -> i1
  %s28 = comb.extract %r from 28 : (i128) -> i1
  %s29 = comb.extract %r from 29 : (i128) -> i1
  %s30 = comb.extract %r from 30 : (i128) -> i1
  %s31 = comb.extract %r from 31 : (i128) -> i1
  %s32 = comb.extract %r from 32 : (i128) -> i1
  %s33 = comb.extract %r from 33 : (i128) -> i1
  %s34 = comb.extract %r from 34 : (i128) -> i1
  %s35 = comb.extract %r from 35 : (i128) -> i1
  %s36 = comb.extract %r from 36 : (i128) -> i1
  %s37 = comb.extract %r from 37 : (i128) -> i1
  %s38 = comb.extract %r from 38 : (i128) -> i1
  %s39 = comb.extract %r from 39 : (i128) -> i1
  %s40 = comb.extract %r from 40 : (i128) -> i1
  %s41 = comb.extract %r from 41 : (i128) -> i1
  %s42 = comb.extract %r from 42 : (i128) -> i1
  %s43 = comb.extract %r from 43 : (i128) -> i1
  %s44 = comb.extract %r from 44 : (i128) -> i1
  %s45 = comb.extract %r from 45 : (i128) -> i1
  %s46 = comb.extract %r from 46 : (i128) -> i1
  %s47 = comb.extract %r from 47 : (i128) -> i1
  %s48 = comb.extract %r from 48 : (i128) -> i1
  %s49 = comb.extract %r from 49 : (i128) -> i1
  %s50 = comb.extract %r from 50 : (i128) -> i1
  %s51 = comb.extract %r from 51 : (i128) -> i1
  %s52 = comb.extract %r from 52 : (i128) -> i1
  %s53 = comb.extract %r from 53 : (i128) -> i1
  %s54 = comb.extract %r from 54 : (i128) -> i1
  %s55 = comb.extract %r from 55 : (i128) -> i1
  %s56 = comb.extract %r from 56 : (i128) -> i1
  %s57 = comb.extract %r from 57 : (i128) -> i1
  %s58 = comb.extract %r from 58 : (i128) -> i1
  %s59 = comb.extract %r from 59 : (i128) -> i1
  %s60 = comb.extract %r from 60 : (i128) -> i1
  %s61 = comb.extract %r from 61 : (i128) -> i1
  %s62 = comb.extract %r from 62 : (i128) -> i1
  %s63 = comb.extract %r from 63 : (i128) -> i1
  %s64 = comb.extract %r from 64 : (i128) -> i1
  %s65 = comb.extract %r from 65 : (i128) -> i1
  %s66 = comb.extract %r from 66 : (i128) -> i1
  %s67 = comb.extract %r from 67 : (i128) -> i1
  %s68 = comb.extract %r from 68 : (i128) -> i1
  %s69 = comb.extract %r from 69 : (i128) -> i1
  %s70 = comb.extract %r from 70 : (i128) -> i1
  %s71 = comb.extract %r from 71 : (i128) -> i1
  %s72 = comb.extract %r from 72 : (i128) -> i1
  %s73 = comb.extract %r from 73 : (i128) -> i1
  %s74 = comb.extract %r from 74 : (i128) -> i1
  %s75 = comb.extract %r from 75 : (i128) -> i1
  %s76 = comb.extract %r from 76 : (i128) -> i1
  %s77 = comb.extract %r from 77 : (i128) -> i1
  %s78 = comb.extract %r from 78 : (i128) -> i1
  %s79 = comb.extract %r from 79 : (i128) -> i1
  %s80 = comb.extract %r from 80 : (i128) -> i1
  %s81 = comb.extract %r from 81 : (i128) -> i1
  %s82 = comb.extract %r from 82 : (i128) -> i1
  %s83 = comb.extract %r from 83 : (i128) -> i1
  %s84 = comb.extract %r from 84 : (i128) -> i1
  %s85 = comb.extract %r from 85 : (i128) -> i1
  %s86 = comb.extract %r from 86 : (i128) -> i1
  %s87 = comb.extract %r from 87 : (i128) -> i1
  %s88 = comb.extract %r from 88 : (i128) -> i1
  %s89 = comb.extract %r from 89 : (i128) -> i1
  %s90 = comb.extract %r from 90 : (i128) -> i1
  %s91 = comb.extract %r from 91 : (i128) -> i1
  %s92 = comb.extract %r from 92 : (i128) -> i1
  %s93 = comb.extract %r from 93 : (i128) -> i1
  %s94 = comb.extract %r from 94 : (i128) -> i1
  %s95 = comb.extract %r from 95 : (i128) -> i1
  %s96 = comb.extract %r from 96 : (i128) -> i1
  %s97 = comb.extract %r from 97 : (i128) -> i1
  %s98 = comb.extract %r from 98 : (i128) -> i1
  %s99 = comb.extract %r from 99 : (i128) -> i1
  %s100 = comb.extract %r from 100 : (i128) -> i1
  %s101 = comb.extract %r from 101 : (i128) -> i1
  %s102 = comb.extract %r from 102 : (i128) -> i1
  %s103 = comb.extract %r from 103 : (i128) -> i1
  %s104 = comb.extract %r from 104 : (i128) -> i1
  %s105 = comb.extract %r from 105 : (i128) -> i1
  %s106 = comb.extract %r from 106 : (i128) -> i1
  %s107 = comb.extract %r from 107 : (i128) -> i1
  %s108 = comb.extract %r from 108 : (i128) -> i1
  %s109 = comb.extract %r from 109 : (i128) -> i1
  %s110 = comb.extract %r from 110 : (i128) -> i1
  %s111 = comb.extract %r from 111 : (i128) -> i1
  %s112 = comb.extract %r from 112 : (i128) -> i1
  %s113 = comb.extract %r from 113 : (i128) -> i1
  %s114 = comb.extract %r from 114 : (i128) -> i1
  %s115 = comb.extract %r from 115 : (i128) -> i1
  %s116 = comb.extract %r from 116 : (i128) -> i1
  %s117 = comb.extract %r from 117 : (i128) -> i1
  %s118 = comb.extract %r from 118 : (i128) -> i1
  %s119 = comb.extract %r from 119 : (i128) -> i1
  %s120 = comb.extract %r from 120 : (i128) -> i1
  %s121 = comb.extract %r from 121 : (i128) -> i1
  %s122 = comb.extract %r from 122 : (i128) -> i1
  %s123 = comb.extract %r from 123 : (i128) -> i1
  %s124 = comb.extract %r from 124 : (i128) -> i1
  %s125 = comb.extract %r from 125 : (i128) -> i1
  %s126 = comb.extract %r from 126 : (i128) -> i1
  %s127 = comb.extract %r from 127 : (i128) -> i1
  %2 = hw.array_create %s127, %s126, %s125, %s124, %s123, %s122, %s121, %s120, %s119, %s118, %s117, %s116, %s115, %s114, %s113, %s112, %s111, %s110, %s109, %s108, %s107, %s106, %s105, %s104, %s103, %s102, %s101, %s100, %s99, %s98, %s97, %s96, %s95, %s94, %s93, %s92, %s91, %s90, %s89, %s88, %s87, %s86, %s85, %s84, %s83, %s82, %s81, %s80, %s79, %s78, %s77, %s76, %s75, %s74, %s73, %s72, %s71, %s70, %s69, %s68, %s67, %s66, %s65, %s64, %s63, %s62, %s61, %s60, %s59, %s58, %s57, %s56, %s55, %s54, %s53, %s52, %s51, %s50, %s49, %s48, %s47, %s46, %s45, %s44, %s43, %s42, %s41, %s40, %s39, %s38, %s37, %s36, %s35, %s34, %s33, %s32, %s31, %s30, %s29, %s28, %s27, %s26, %s25, %s24, %s23, %s22, %s21, %s20, %s19, %s18, %s17, %s16, %s15, %s14, %s13, %s12, %s11, %s10, %s9, %s8, %s7, %s6, %s5, %s4, %s3, %s2, %s1, %s0 : i1
  %3 = hw.array_get %2[%a] : !hw.array<128xi1>, i7
  hw.output %3 : i1
}
