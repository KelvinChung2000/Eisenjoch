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

module \$lut_ram_quad #(
	parameter ADDRESS = 5, WIDTH = 2,
	parameter [(WIDTH << ADDRESS)-1:0] CONTENTS = 0
) (
	input CLK, WE,
	input [ADDRESS-1:0] ADDR_A, ADDR_B, ADDR_C, ADDR_D,
	input [WIDTH-1:0] WD,
	output [WIDTH-1:0] RD_A, RD_B, RD_C, RD_D
);
	generate case (ADDRESS)
	5: RAM32M #(
		.INIT_A(CONTENTS), .INIT_B(CONTENTS), .INIT_C(CONTENTS), .INIT_D(CONTENTS)
	) _TECHMAP_REPLACE_ (
		.ADDRA(ADDR_D), .ADDRB(ADDR_C), .ADDRC(ADDR_B), .ADDRD(ADDR_A),
		.DOA(RD_D), .DOB(RD_C), .DOC(RD_B), .DOD(RD_A),
		.DIA(WD), .DIB(WD), .DIC(WD), .DID(WD),
		.WE(WE), .WCLK(CLK)
	);
	6: RAM64M #(
		.INIT_A(CONTENTS), .INIT_B(CONTENTS), .INIT_C(CONTENTS), .INIT_D(CONTENTS)
	) _TECHMAP_REPLACE_ (
		.ADDRA(ADDR_D), .ADDRB(ADDR_C), .ADDRC(ADDR_B), .ADDRD(ADDR_A),
		.DOA(RD_D), .DOB(RD_C), .DOC(RD_B), .DOD(RD_A),
		.DIA(WD), .DIB(WD), .DIC(WD), .DID(WD),
		.WE(WE), .WCLK(CLK)
	);
	endcase endgenerate
endmodule
