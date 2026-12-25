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


// Black boxes with the ports, parameters and attributes of cells_sim.v, for the
// cells that the map files use.

(* blackbox *) module LUT1 #(parameter [1:0] INIT = 0) (output O, input I0); endmodule
(* blackbox *) module LUT2 #(parameter [3:0] INIT = 0) (output O, input I0, I1); endmodule
(* blackbox *) module LUT3 #(parameter [7:0] INIT = 0) (output O, input I0, I1, I2); endmodule
(* blackbox *) module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3); endmodule
(* blackbox *) module LUT5 #(parameter [31:0] INIT = 0) (output O, input I0, I1, I2, I3, I4); endmodule
(* blackbox *) module LUT6 #(parameter [63:0] INIT = 0) (output O, input I0, I1, I2, I3, I4, I5); endmodule
(* blackbox *) module INV (output O, input I); endmodule
(* blackbox *) module MUXF7 (output O, input I0, I1, S); endmodule
(* blackbox *) module MUXF8 (output O, input I0, I1, S); endmodule
(* blackbox *) module MUXF9 (output O, input I0, I1, S); endmodule
(* blackbox *) module CARRY4 (output [3:0] CO, O, input CI, CYINIT, input [3:0] DI, S); endmodule

(* blackbox *) module FDRE #(parameter [0:0] INIT = 0) (output Q, (* clkbuf_sink *) input C, input CE, D, R); endmodule
(* blackbox *) module FDRE_1 #(parameter [0:0] INIT = 0) (output Q, (* clkbuf_sink *) input C, input CE, D, R); endmodule
(* blackbox *) module FDSE #(parameter [0:0] INIT = 1) (output Q, (* clkbuf_sink *) input C, input CE, D, S); endmodule
(* blackbox *) module FDSE_1 #(parameter [0:0] INIT = 1) (output Q, (* clkbuf_sink *) input C, input CE, D, S); endmodule
(* blackbox *) module FDCE #(parameter [0:0] INIT = 0) (output Q, (* clkbuf_sink *) input C, input CE, CLR, D); endmodule
(* blackbox *) module FDCE_1 #(parameter [0:0] INIT = 0) (output Q, (* clkbuf_sink *) input C, input CE, CLR, D); endmodule
(* blackbox *) module FDPE #(parameter [0:0] INIT = 1) (output Q, (* clkbuf_sink *) input C, input CE, D, PRE); endmodule
(* blackbox *) module FDPE_1 #(parameter [0:0] INIT = 1) (output Q, (* clkbuf_sink *) input C, input CE, D, PRE); endmodule
(* blackbox *) module LDCE #(parameter [0:0] INIT = 0, IS_G_INVERTED = 0) (output Q, input CLR, D, G, GE); endmodule
(* blackbox *) module LDPE #(parameter [0:0] INIT = 1, IS_G_INVERTED = 0) (output Q, input D, G, GE, PRE); endmodule

(* blackbox *) module IBUF (output O, (* iopad_external_pin *) input I); endmodule
(* blackbox *) module OBUF ((* iopad_external_pin *) output O, input I); endmodule
(* blackbox *) module BUFG ((* clkbuf_driver *) output O, input I); endmodule
