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


(* blackbox *) module \$__ICE40_CARRY_WRAPPER #(parameter LUT = 0, I3_IS_CI = 0) (output CO, O, input A, B, CI, I0, I3); endmodule
(* blackbox *) module SB_DFF (output Q, input C, D); endmodule
(* blackbox *) module SB_DFFE (output Q, input C, E, D); endmodule
(* blackbox *) module SB_DFFR (output Q, input C, R, D); endmodule
(* blackbox *) module SB_DFFS (output Q, input C, S, D); endmodule
(* blackbox *) module SB_DFFER (output Q, input C, E, R, D); endmodule
(* blackbox *) module SB_DFFES (output Q, input C, E, S, D); endmodule
(* blackbox *) module SB_DFFSR (output Q, input C, R, D); endmodule
(* blackbox *) module SB_DFFSS (output Q, input C, S, D); endmodule
(* blackbox *) module SB_DFFESR (output Q, input C, E, R, D); endmodule
(* blackbox *) module SB_DFFESS (output Q, input C, E, S, D); endmodule
(* blackbox *) module SB_DFFN (output Q, input C, D); endmodule
(* blackbox *) module SB_DFFNE (output Q, input C, E, D); endmodule
(* blackbox *) module SB_DFFNR (output Q, input C, R, D); endmodule
(* blackbox *) module SB_DFFNS (output Q, input C, S, D); endmodule
(* blackbox *) module SB_DFFNER (output Q, input C, E, R, D); endmodule
(* blackbox *) module SB_DFFNES (output Q, input C, E, S, D); endmodule
(* blackbox *) module SB_DFFNSR (output Q, input C, R, D); endmodule
(* blackbox *) module SB_DFFNSS (output Q, input C, S, D); endmodule
(* blackbox *) module SB_DFFNESR (output Q, input C, E, R, D); endmodule
(* blackbox *) module SB_DFFNESS (output Q, input C, E, S, D); endmodule
