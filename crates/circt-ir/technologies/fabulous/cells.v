/*
 *  yosys -- Yosys Open SYnthesis Suite
 *
 *  Copyright (C) 2012  Claire Xenia Wolf <claire@yosyshq.com>
 *
 *  Permission to use, copy, modify, and/or distribute this software for any
 *  purpose with or without fee is hereby granted, provided that the above
 *  copyright notice and this permission notice appear in all copies.
 *
 *  THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
 *  WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
 *  MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
 *  ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
 *  WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
 *  ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
 *  OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
 *
 */


// Black boxes with the ports and parameters of primitives/prims.v in FABulous, for
// the cells that the map files use.

(* blackbox, area = 1 *) module LUT1 #(parameter [1:0] INIT = 0) (output O, input I0); endmodule
(* blackbox, area = 1 *) module LUT2 #(parameter [3:0] INIT = 0) (output O, input I0, I1); endmodule
(* blackbox, area = 1 *) module LUT3 #(parameter [7:0] INIT = 0) (output O, input I0, I1, I2); endmodule
(* blackbox, area = 1, bel = "FABULOUS_LC", net_delay = 3000 *) module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3); endmodule
(* blackbox *) module LUT5 #(parameter [31:0] INIT = 0) (output O, input I0, I1, I2, I3, I4); endmodule
(* blackbox *) module LUT6 #(parameter [63:0] INIT = 0) (output O, input I0, I1, I2, I3, I4, I5); endmodule
(* blackbox, area = 1, bel = "FABULOUS_LC" *) module LUT4_HA #(parameter [15:0] INIT = 0, parameter I0MUX = 1'b1) (output O, (* chain_out = "Co" *) output Co, input I0, I1, I2, I3, (* chain_in = "Ci", dedicated *) input Ci); endmodule

(* blackbox, area = 1 *) module LUTFF (input CLK, D, output O); endmodule
(* blackbox, area = 1 *) module LUTFF_E (output O, input CLK, E, D); endmodule
(* blackbox, area = 1 *) module LUTFF_SR (output O, input CLK, R, D); endmodule
(* blackbox, area = 1 *) module LUTFF_SS (output O, input CLK, S, D); endmodule
(* blackbox, area = 1 *) module LUTFF_ESR (output O, input CLK, E, R, D); endmodule
(* blackbox, area = 1 *) module LUTFF_ESS (output O, input CLK, E, S, D); endmodule

(* blackbox, bel = "RegFile_32x4" *) module RegFile_32x4 #(parameter [0:0] AD_reg = 0, BD_reg = 0) (input D0, D1, D2, D3, W_ADR0, W_ADR1, W_ADR2, W_ADR3, W_ADR4, W_en,
  output AD0, AD1, AD2, AD3, input A_ADR0, A_ADR1, A_ADR2, A_ADR3, A_ADR4, output BD0, BD1, BD2, BD3, input B_ADR0, B_ADR1, B_ADR2, B_ADR3, B_ADR4, CLK); endmodule

(* blackbox, bel = "MULADD" *) module MULADD #(parameter A_reg = 1'b0, B_reg = 1'b0, C_reg = 1'b0, ACC = 1'b0, signExtension = 1'b0, ACCout = 1'b0) (
  input A7, A6, A5, A4, A3, A2, A1, A0, B7, B6, B5, B4, B3, B2, B1, B0,
  input C19, C18, C17, C16, C15, C14, C13, C12, C11, C10, C9, C8, C7, C6, C5, C4, C3, C2, C1, C0,
  output Q19, Q18, Q17, Q16, Q15, Q14, Q13, Q12, Q11, Q10, Q9, Q8, Q7, Q6, Q5, Q4, Q3, Q2, Q1, Q0, input clr, input CLK); endmodule
