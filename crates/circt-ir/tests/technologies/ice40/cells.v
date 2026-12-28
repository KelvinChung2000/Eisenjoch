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


(* blackbox, area = 1, bel = "LOGIC_CELL" *) module \$__ICE40_CARRY_WRAPPER #(parameter LUT = 0, I3_IS_CI = 0) ((* chain_out = "COUT" *) output CO, output O, input A, B, (* chain_in = "CIN" *) input CI, input I0, I3); endmodule
(* blackbox, area = 1 *) module SB_DFF (output Q, input C, D); endmodule
(* blackbox, area = 1 *) module SB_DFFE (output Q, input C, E, D); endmodule
(* blackbox, area = 1 *) module SB_DFFR (output Q, input C, R, D); endmodule
(* blackbox, area = 1 *) module SB_DFFS (output Q, input C, S, D); endmodule
(* blackbox, area = 1 *) module SB_DFFER (output Q, input C, E, R, D); endmodule
(* blackbox, area = 1 *) module SB_DFFES (output Q, input C, E, S, D); endmodule
(* blackbox, area = 1 *) module SB_DFFSR (output Q, input C, R, D); endmodule
(* blackbox, area = 1 *) module SB_DFFSS (output Q, input C, S, D); endmodule
(* blackbox, area = 1 *) module SB_DFFESR (output Q, input C, E, R, D); endmodule
(* blackbox, area = 1 *) module SB_DFFESS (output Q, input C, E, S, D); endmodule
(* blackbox, area = 1 *) module SB_DFFN (output Q, input C, D); endmodule
(* blackbox, area = 1 *) module SB_DFFNE (output Q, input C, E, D); endmodule
(* blackbox, area = 1 *) module SB_DFFNR (output Q, input C, R, D); endmodule
(* blackbox, area = 1 *) module SB_DFFNS (output Q, input C, S, D); endmodule
(* blackbox, area = 1 *) module SB_DFFNER (output Q, input C, E, R, D); endmodule
(* blackbox, area = 1 *) module SB_DFFNES (output Q, input C, E, S, D); endmodule
(* blackbox, area = 1 *) module SB_DFFNSR (output Q, input C, R, D); endmodule
(* blackbox, area = 1 *) module SB_DFFNSS (output Q, input C, S, D); endmodule
(* blackbox, area = 1 *) module SB_DFFNESR (output Q, input C, E, R, D); endmodule
(* blackbox, area = 1 *) module SB_DFFNESS (output Q, input C, E, S, D); endmodule
(* blackbox, area = 32 *) module SB_RAM40_4K #(parameter WRITE_MODE = 0, READ_MODE = 0) (output [15:0] RDATA, input RCLK, RCLKE, RE, input [10:0] RADDR, input WCLK, WCLKE, WE, input [10:0] WADDR, input [15:0] MASK, WDATA); endmodule
(* blackbox, area = 1024 *) module SB_SPRAM256KA (input [13:0] ADDRESS, input [15:0] DATAIN, input [3:0] MASKWREN, input WREN, CHIPSELECT, CLOCK, STANDBY, SLEEP, POWEROFF, output [15:0] DATAOUT); endmodule
(* blackbox, area = 1, bel = "LOGIC_CELL", net_delay = 0 *) module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3); endmodule
